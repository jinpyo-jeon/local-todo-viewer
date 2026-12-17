mod tasks;
use eframe::egui;
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use notify::{Event, EventKind, RecursiveMode, Watcher};
use rusqlite::{Connection, params};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const MAIN: &str = "TODO.md";

fn tab_title(name: &str) -> Option<&str> {
    if name == MAIN {
        return Some("Todo");
    }
    name.strip_prefix("TODO-")?
        .strip_suffix(".md")
        .filter(|s| !s.trim().is_empty())
}

fn init_history(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS snapshots(id INTEGER PRIMARY KEY, saved_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, markdown TEXT NOT NULL)")?;
    if !db
        .prepare("SELECT * FROM snapshots LIMIT 0")?
        .column_names()
        .contains(&"file")
    {
        db.execute_batch("ALTER TABLE snapshots ADD COLUMN file TEXT NOT NULL DEFAULT 'TODO.md'")?;
    }
    db.execute_batch("CREATE INDEX IF NOT EXISTS snapshots_file_id ON snapshots(file,id)")
}

#[derive(Default)]
struct Tab {
    issues: Vec<String>,
    live: String,
    selected: Option<i64>,
    show_notes: bool,
    exceptions: std::collections::HashSet<egui::Id>,
    status: Option<String>,
}

struct Viewer {
    root: PathBuf,
    db: Connection,
    tabs: std::collections::BTreeMap<String, Tab>,
    active: String,
    cache: CommonMarkCache,
    changed: Arc<AtomicBool>,
    watcher: Option<notify::RecommendedWatcher>,
    status: Option<String>,
}

impl Viewer {
    fn new(root: PathBuf, db: Connection) -> rusqlite::Result<Self> {
        init_history(&db)?;
        Ok(Self {
            root,
            db,
            tabs: Default::default(),
            active: MAIN.into(),
            cache: CommonMarkCache::default(),
            changed: Arc::new(AtomicBool::new(true)),
            watcher: None,
            status: None,
        })
    }

    fn refresh(&mut self) -> std::io::Result<()> {
        let mut names = vec![MAIN.to_owned()];
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            if let Ok(name) = entry.file_name().into_string()
                && name != MAIN
                && tab_title(&name).is_some()
                && entry.file_type()?.is_file()
            {
                names.push(name);
            }
        }
        self.tabs.retain(|name, _| names.contains(name));
        if !self.tabs.contains_key(&self.active) {
            self.active = MAIN.into();
        }
        for name in names {
            let path = self.root.join(&name);
            let tab = self.tabs.entry(name.clone()).or_default();
            tab.status = match std::fs::read_to_string(path) {
                Ok(text) => {
                    tab.issues = tasks::errors(&text);
                    tab.live = tasks::display(&text);
                    self.db.execute("INSERT INTO snapshots(file, markdown) SELECT ?1, ?2 WHERE (SELECT markdown FROM snapshots WHERE file=?1 ORDER BY id DESC LIMIT 1) IS NOT ?2", params![name,text])
                        .err().map(|e|format!("Snapshot failed for {name}: {e}"))
                }
                Err(e) => Some(format!("Cannot read {name}: {e}")),
            };
        }
        Ok(())
    }
}

fn history(db: &Connection, name: &str) -> rusqlite::Result<Vec<(i64, String)>> {
    let mut query =
        db.prepare("SELECT id, saved_at FROM snapshots WHERE file=?1 ORDER BY id DESC")?;
    query
        .query_map([name], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}

fn task(line: &str) -> Option<(&str, &str, &str)> {
    let (done, text) = if let Some(text) = line.strip_prefix("- [ ] ") {
        (false, text)
    } else {
        (
            true,
            line.strip_prefix("- [x] ")
                .or_else(|| line.strip_prefix("- [X] "))?,
        )
    };
    let (priority, text) = text
        .split_once(' ')
        .filter(|(p, _)| matches!(*p, "P0" | "P1" | "P2" | "P3"))
        .unwrap_or(("—", text));
    let (status, text) = text
        .split_once(": ")
        .filter(|(s, _)| matches!(*s, "In progress" | "Blocked" | "Waiting" | "To do"))
        .unwrap_or(("To do", text));
    Some((if done { "Done" } else { status }, priority, text))
}

#[test]
fn task_fields_preserve_legacy_text_and_completion() {
    assert_eq!(
        task("- [ ] Check: fees"),
        Some(("To do", "—", "Check: fees"))
    );
    assert_eq!(
        task("- [ ] P0 Blocked: Verify"),
        Some(("Blocked", "P0", "Verify"))
    );
    assert_eq!(
        task("- [x] P1 In progress: Audit"),
        Some(("Done", "P1", "Audit"))
    );
}

fn field(ui: &mut egui::Ui, value: &str, width: f32) {
    use egui::{Color32, RichText};
    let color = match value {
        "P0" | "Blocked" => Color32::from_rgb(255, 128, 116),
        "P1" | "Waiting" => Color32::from_rgb(255, 195, 94),
        "P2" | "In progress" => Color32::from_rgb(103, 188, 255),
        "Done" => Color32::from_rgb(113, 215, 158),
        _ => Color32::from_rgb(192, 202, 220),
    };
    let color = if ui.visuals().dark_mode {
        color
    } else {
        color.gamma_multiply(0.48).to_opaque()
    };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 22.), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, 5., color.gamma_multiply(0.14));
    ui.put(
        rect,
        egui::Label::new(RichText::new(value).strong().color(color)),
    );
}

fn visible_list(text: &str) -> &str {
    text.strip_prefix("<!--")
        .and_then(|s| s.split_once("-->"))
        .map_or(text, |(_, body)| body.trim_start())
}

#[test]
fn formatting_note_is_not_a_task() {
    assert_eq!(
        visible_list("<!--\n- [ ] P0 Example\n-->\n# Todo"),
        "# Todo"
    );
}

fn show_list(
    ui: &mut egui::Ui,
    cache: &mut CommonMarkCache,
    text: &str,
    show_notes: bool,
    exceptions: &mut std::collections::HashSet<egui::Id>,
) {
    use egui::{Color32, RichText};
    let accent = if ui.visuals().dark_mode {
        Color32::from_rgb(116, 187, 255)
    } else {
        Color32::from_rgb(25, 99, 188)
    };
    let text = visible_list(text);
    let mut lines = text.split_inclusive('\n').peekable();
    let mut offset = 0;
    let mut prose = 0;
    let mut section = "";
    while let Some(line) = lines.next() {
        let start = offset;
        offset += line.len();
        let heading = line
            .split_once(' ')
            .filter(|(prefix, _)| matches!(*prefix, "#" | "##" | "###" | "####"));
        let row = task(line.trim_end());
        if heading.is_none() && row.is_none() {
            continue;
        }
        let before = text[prose..start].trim();
        if !before.is_empty() {
            CommonMarkViewer::new().show(ui, cache, before);
        }
        if let Some((level, name)) = heading {
            let name = name.trim();
            match level {
                "#" => {
                    ui.add_space(12.);
                    ui.label(RichText::new(name).size(27.).strong());
                }
                "##" => {
                    section = name;
                    ui.add_space(16.);
                    ui.label(RichText::new(name).size(21.).strong());
                }
                _ => {
                    ui.add_space(19.);
                    ui.label(RichText::new(name).size(18.).color(accent));
                    ui.add_space(3.);
                    ui.separator();
                }
            }
        }
        if let Some((status, priority, body)) = row {
            let details = offset;
            while let Some(note) = lines.next_if(|s| s.starts_with("  - ")) {
                offset += note.len();
            }
            let id = egui::Id::new((section, start, body));
            let open = show_notes ^ exceptions.contains(&id);
            let narrow = ui.available_width() < 530.;
            ui.add_space(6.);
            ui.horizontal_top(|ui| {
                let (rect, response) = ui.allocate_exact_size(
                    egui::vec2(18., 22.),
                    if details < offset {
                        egui::Sense::click()
                    } else {
                        egui::Sense::hover()
                    },
                );
                if details < offset {
                    if response.clicked() && !exceptions.remove(&id) {
                        exceptions.insert(id);
                    }
                    let color = if response.hovered() {
                        accent
                    } else {
                        ui.visuals().text_color()
                    };
                    let points = if open {
                        [(-4., -2.), (0., 2.), (4., -2.)]
                    } else {
                        [(-2., -4.), (2., 0.), (-2., 4.)]
                    };
                    ui.painter().add(egui::Shape::line(
                        points
                            .map(|(x, y)| rect.center() + egui::vec2(x, y))
                            .to_vec(),
                        egui::Stroke::new(1.8, color),
                    ));
                    response.on_hover_text(if open { "Hide note" } else { "Show note" });
                }
                let width = ui.available_width();
                ui.vertical(|ui| {
                    ui.set_width(if narrow { width } else { width - 136. });
                    ui.add_space(1.);
                    ui.visuals_mut().override_text_color = Some(ui.visuals().strong_text_color());
                    CommonMarkViewer::new().show(ui, cache, body);
                    if narrow {
                        ui.horizontal(|ui| {
                            field(ui, status, 86.);
                            field(ui, priority, 34.);
                        });
                    }
                });
                if !narrow {
                    field(ui, status, 86.);
                    field(ui, priority, 34.);
                }
            });
            if open && details < offset {
                ui.horizontal_top(|ui| {
                    ui.add_space(26.);
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        ui.style_mut()
                            .text_styles
                            .insert(egui::TextStyle::Body, egui::FontId::proportional(14.));
                        CommonMarkViewer::new().show(ui, cache, &text[details..offset]);
                    });
                });
            }
            ui.add_space(5.);
        }
        prose = offset;
    }
    CommonMarkViewer::new().show(ui, cache, &text[prose..]);
}

impl eframe::App for Viewer {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if self.changed.swap(false, Ordering::AcqRel) {
            self.status = self.refresh().err().map(|e| e.to_string());
        }
        egui::TopBottomPanel::top("files").show(ctx, |ui| {
            if let Some(error) = &self.status {
                ui.label(error);
            }
            ui.add_space(5.);
            ui.horizontal_wrapped(|ui| {
                for name in std::iter::once(MAIN)
                    .chain(self.tabs.keys().map(String::as_str).filter(|n| *n != MAIN))
                {
                    if ui
                        .selectable_label(self.active == name, tab_title(name).unwrap())
                        .on_hover_text(name)
                        .clicked()
                    {
                        self.active = name.to_owned();
                    }
                }
            });
            ui.add_space(5.);
        });
        let Some(tab) = self.tabs.get_mut(&self.active) else {
            return;
        };
        egui::TopBottomPanel::top("history").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(42.);
                ui.add_space(10.);
                if ui
                    .selectable_label(tab.selected.is_none(), "Live")
                    .clicked()
                {
                    tab.selected = None;
                }
                ui.menu_button("History", |ui| match history(&self.db, &self.active) {
                    Ok(rows) => {
                        egui::ScrollArea::vertical()
                            .max_height(320.0)
                            .show(ui, |ui| {
                                if rows.is_empty() {
                                    ui.label("No snapshots yet");
                                }
                                for (id, stamp) in rows {
                                    if ui
                                        .selectable_label(
                                            tab.selected == Some(id),
                                            format!("{stamp} UTC · #{id}"),
                                        )
                                        .clicked()
                                    {
                                        tab.selected = Some(id);
                                        ui.close_menu();
                                    }
                                }
                            });
                    }
                    Err(e) => {
                        ui.label(format!("History unavailable: {e}"));
                    }
                });
                if let Some(id) = tab.selected {
                    ui.label(format!("Snapshot #{id}"));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(10.);
                    if ui
                        .button(if tab.show_notes {
                            "Collapse all"
                        } else {
                            "Expand all"
                        })
                        .clicked()
                    {
                        tab.show_notes = !tab.show_notes;
                        tab.exceptions.clear();
                    }
                });
            });
            if !tab.issues.is_empty() && tab.selected.is_none() {
                ui.collapsing(
                    format!("{} format issues in {}", tab.issues.len(), self.active),
                    |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(120.)
                            .show(ui, |ui| {
                                for issue in &tab.issues {
                                    ui.colored_label(
                                        ui.visuals().warn_fg_color,
                                        format!("{}:{issue}", self.active),
                                    );
                                }
                            });
                    },
                );
            }
            if let Some(status) = &tab.status {
                ui.label(status);
            }
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            let snapshot = tab.selected.map(|id| {
                self.db.query_row(
                    "SELECT markdown FROM snapshots WHERE id=?1 AND file=?2",
                    params![id, self.active],
                    |r| Ok(tasks::display(&r.get::<_, String>(0)?)),
                )
            });
            let text = match &snapshot {
                Some(Ok(text)) => text,
                Some(Err(e)) => {
                    ui.label(format!("Snapshot unavailable: {e}"));
                    return;
                }
                None => &tab.live,
            };
            egui::ScrollArea::vertical()
                .id_salt(&self.active)
                .show(ui, |ui| {
                    let margin = (ui.available_width() * 0.045).clamp(8., 40.) as i8;
                    egui::Frame::NONE
                        .inner_margin(egui::Margin::symmetric(margin, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            show_list(
                                ui,
                                &mut self.cache,
                                text,
                                tab.show_notes,
                                &mut tab.exceptions,
                            );
                            ui.add_space(30.);
                        });
                });
        });
    }
}

#[test]
fn tabs_keep_legacy_history_and_track_background_changes() {
    let root = std::env::temp_dir().join(format!("todo-tabs-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE snapshots(id INTEGER PRIMARY KEY,saved_at TEXT DEFAULT CURRENT_TIMESTAMP,markdown TEXT); INSERT INTO snapshots(markdown) VALUES('legacy')").unwrap();
    let mut app = Viewer::new(root.clone(), db).unwrap();
    std::fs::write(root.join(MAIN), "legacy").unwrap();
    std::fs::write(root.join("README.md"), "ignore").unwrap();
    app.refresh().unwrap();
    let other = "TODO-Work.md";
    std::fs::write(root.join(other), "legacy").unwrap();
    app.refresh().unwrap();
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(history(&app.db, MAIN).unwrap()[0].0, 1);
    std::fs::write(root.join(other), "changed").unwrap();
    app.refresh().unwrap();
    assert_eq!(app.tabs[other].live, "changed");
    assert_eq!(history(&app.db, other).unwrap().len(), 2);
    assert_eq!(history(&app.db, MAIN).unwrap().len(), 1);
    app.active = other.into();
    std::fs::remove_file(root.join(other)).unwrap();
    app.refresh().unwrap();
    assert_eq!(app.active, MAIN);
    assert_eq!(app.tabs.len(), 1);
    std::fs::remove_dir_all(root).unwrap();
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let args: Vec<_> = std::env::args().skip(1).collect();
    if !args.is_empty() && args[0] != "--snapshot" {
        return tasks::run(&root, &args);
    }
    let db = Connection::open(root.join("history.sqlite3"))?;
    let mut viewer = Viewer::new(root.clone(), db)?;
    if std::env::args().nth(1).as_deref() == Some("--snapshot") {
        viewer.refresh()?;
        if let Some(error) = viewer.tabs.values().find_map(|tab| tab.status.as_ref()) {
            return Err(error.clone().into());
        }
        return Ok(());
    }
    eframe::run_native(
        "Todo",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([900., 780.])
                .with_min_inner_size([320., 360.]),
            ..Default::default()
        },
        Box::new(move |cc| {
            cc.egui_ctx.style_mut(|style| {
                style
                    .text_styles
                    .insert(egui::TextStyle::Body, egui::FontId::proportional(15.5));
                style
                    .text_styles
                    .insert(egui::TextStyle::Button, egui::FontId::proportional(14.));
                style.spacing.button_padding = egui::vec2(10., 5.);
                if style.visuals.dark_mode {
                    style.visuals.panel_fill = egui::Color32::from_rgb(25, 28, 34);
                    style.visuals.override_text_color = None;
                    style.visuals.widgets.noninteractive.fg_stroke.color =
                        egui::Color32::from_rgb(174, 183, 197);
                }
            });
            let changed = Arc::clone(&viewer.changed);
            let ctx = cc.egui_ctx.clone();
            let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
                if let Ok(event) = result
                    && (event.need_rescan()
                        || (!matches!(event.kind, EventKind::Access(_))
                            && event.paths.iter().any(|path| {
                                path.file_name()
                                    .and_then(|n| n.to_str())
                                    .and_then(tab_title)
                                    .is_some()
                            })))
                {
                    changed.store(true, Ordering::Release);
                    ctx.request_repaint();
                }
            })?;
            // Watch the directory so atomic saves don't detach the watch.
            watcher.watch(&root, RecursiveMode::NonRecursive)?;
            viewer.watcher = Some(watcher);
            Ok(Box::new(viewer))
        }),
    )?;
    Ok(())
}
