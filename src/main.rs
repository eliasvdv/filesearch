//! filesearch: a Spotlight-style file search for the whole disk.
//!
//!   filesearch show [text] open the popup, optionally with a search filled in
//!   filesearch            show or hide the popup (starts the background process if needed)
//!   filesearch daemon     run the background process (index + popup)
//!   filesearch quit       stop the background process
//!   filesearch bench Q    build the index once and time a search, for testing

mod index;
mod theme;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use index::{Hit, Index};
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

const MAX_RESULTS: usize = 50;
const VISIBLE_ROWS: i32 = 9;
const ROW_HEIGHT: i32 = 52;
/// Re-scan the disk when the popup opens and the index is older than this.
const STALE_AFTER: Duration = Duration::from_secs(120);

fn socket_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join("filesearch.sock")
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

fn send(cmd: &str) -> bool {
    match UnixStream::connect(socket_path()) {
        Ok(mut s) => s.write_all(format!("{cmd}\n").as_bytes()).is_ok(),
        Err(_) => false,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("toggle") => {
            if !send("toggle") {
                // Not running yet: start it detached; it opens the popup once ready.
                use std::os::unix::process::CommandExt;
                let exe = std::env::current_exe().unwrap_or_else(|_| "filesearch".into());
                let _ = std::process::Command::new(exe)
                    .args(["daemon", "--show"])
                    .stdin(std::process::Stdio::null())
                    .process_group(0)
                    .spawn();
            }
        }
        Some("show") | Some("hide") | Some("quit") => {
            if !send(&args.join(" ")) {
                eprintln!("filesearch is not running");
                std::process::exit(1);
            }
        }
        Some("daemon") => daemon(args.iter().any(|a| a == "--show")),
        Some("bench") => {
            let idx = Index::build(&home());
            println!("indexed {} entries in {} ms", idx.len(), idx.build_ms);
            let q = args.get(1).map(String::as_str).unwrap_or("notes");
            for _ in 0..3 {
                let t = std::time::Instant::now();
                let hits = idx.search(q, MAX_RESULTS);
                println!("search {q:?}: {} hits in {:?}", hits.len(), t.elapsed());
            }
            for h in idx.search(q, 10) {
                println!("  {}", h.path.display());
            }
        }
        Some(other) => {
            eprintln!("unknown command {other:?}; use: filesearch [toggle|show|hide|quit|daemon]");
            std::process::exit(2);
        }
    }
}

fn bind_socket() -> Option<UnixListener> {
    let path = socket_path();
    match UnixListener::bind(&path) {
        Ok(l) => Some(l),
        Err(_) => {
            if UnixStream::connect(&path).is_ok() {
                return None; // another instance owns it
            }
            let _ = std::fs::remove_file(&path);
            UnixListener::bind(&path).ok()
        }
    }
}

enum Msg {
    Command(String),
    Indexed,
}

struct Ui {
    window: gtk::Window,
    card: gtk::Box,
    entry: gtk::Entry,
    list: gtk::ListBox,
    status: gtk::Label,
    css: gtk::CssProvider,
    hits: RefCell<Vec<Hit>>,
    index: Arc<RwLock<Arc<Index>>>,
    indexing: Arc<AtomicBool>,
    tx: async_channel::Sender<Msg>,
}

fn daemon(show_now: bool) {
    let Some(listener) = bind_socket() else {
        // Already running: treat this start as a toggle request.
        send("toggle");
        return;
    };
    if gtk::init().is_err() {
        eprintln!("filesearch: could not open the display");
        std::process::exit(1);
    }

    let (tx, rx) = async_channel::unbounded::<Msg>();
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut line = String::new();
                if BufReader::new(stream).read_line(&mut line).is_ok() {
                    let _ = tx.send_blocking(Msg::Command(line.trim().to_string()));
                }
            }
        });
    }

    let ui = Rc::new(build_ui(tx));
    connect_signals(&ui);
    ui.reindex(true);
    if show_now {
        ui.show();
    }

    let main_loop = glib::MainLoop::new(None, false);
    {
        let ui = ui.clone();
        let main_loop = main_loop.clone();
        glib::spawn_future_local(async move {
            while let Ok(msg) = rx.recv().await {
                match msg {
                    Msg::Command(c) => match c.as_str() {
                        "toggle" => {
                            if ui.window.is_visible() { ui.hide() } else { ui.show() }
                        }
                        "show" => ui.show(),
                        c if c.starts_with("show ") => {
                            ui.show();
                            ui.entry.set_text(c[5..].trim());
                            ui.entry.set_position(-1);
                        }
                        "hide" => ui.hide(),
                        "quit" => {
                            let _ = std::fs::remove_file(socket_path());
                            main_loop.quit();
                        }
                        _ => {}
                    },
                    Msg::Indexed => {
                        if ui.window.is_visible() {
                            ui.refresh();
                        }
                    }
                }
            }
        });
    }
    main_loop.run();
}

fn build_ui(tx: async_channel::Sender<Msg>) -> Ui {
    let window = gtk::Window::new();
    window.add_css_class("filesearch");
    window.set_decorated(false);
    window.init_layer_shell();
    window.set_layer(Layer::Overlay);
    window.set_namespace(Some("filesearch"));
    for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
        window.set_anchor(edge, true);
    }
    window.set_exclusive_zone(-1);
    window.set_keyboard_mode(KeyboardMode::Exclusive);

    let card = gtk::Box::new(gtk::Orientation::Vertical, 10);
    card.add_css_class("card");
    card.set_halign(gtk::Align::Center);
    card.set_valign(gtk::Align::Start);
    card.set_size_request(680, -1);

    let entry = gtk::Entry::new();
    entry.add_css_class("query");
    entry.set_placeholder_text(Some("Search files…"));
    entry.set_primary_icon_name(Some("system-search-symbolic"));
    entry.set_hexpand(true);

    let list = gtk::ListBox::new();
    list.add_css_class("results");
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.set_activate_on_single_click(true);

    let scroller = gtk::ScrolledWindow::new();
    scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
    scroller.set_propagate_natural_height(true);
    scroller.set_max_content_height(VISIBLE_ROWS * ROW_HEIGHT);
    scroller.set_child(Some(&list));

    let status = gtk::Label::new(None);
    status.add_css_class("status");

    card.append(&entry);
    card.append(&scroller);
    card.append(&status);
    window.set_child(Some(&card));

    let css = gtk::CssProvider::new();
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_USER);
    }

    Ui {
        window,
        card,
        entry,
        list,
        status,
        css,
        hits: RefCell::new(Vec::new()),
        index: Arc::new(RwLock::new(Arc::new(Index::empty()))),
        indexing: Arc::new(AtomicBool::new(false)),
        tx,
    }
}

impl Ui {
    fn show(self: &Rc<Self>) {
        self.css.load_from_string(&theme::css());
        self.entry.set_text("");
        self.refresh();
        // Keep the card in the upper part of the screen like Spotlight.
        let height = WidgetExt::display(&self.window)
            .monitors()
            .item(0)
            .and_downcast::<gdk::Monitor>()
            .map(|m| m.geometry().height())
            .unwrap_or(1080);
        let top = height * 18 / 100;
        self.card.set_margin_top(top);
        // Never run past the bottom of the screen: room left minus the search line and padding.
        if let Some(scroller) = self.entry.next_sibling().and_downcast::<gtk::ScrolledWindow>() {
            let room = (height - top - 140).max(ROW_HEIGHT * 2);
            scroller.set_max_content_height((VISIBLE_ROWS * ROW_HEIGHT).min(room));
        }
        self.window.set_visible(true);
        self.window.present();
        self.entry.grab_focus();
        self.reindex(false);
    }

    fn hide(&self) {
        self.window.set_visible(false);
    }

    fn reindex(self: &Rc<Self>, force: bool) {
        let stale = self.index.read().map(|i| i.len() == 0 || i.built_at.elapsed() > STALE_AFTER).unwrap_or(true);
        if !(force || stale) || self.indexing.swap(true, Ordering::SeqCst) {
            return;
        }
        let index = self.index.clone();
        let busy = self.indexing.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let fresh = Arc::new(Index::build(&home()));
            if let Ok(mut slot) = index.write() {
                *slot = fresh;
            }
            // The scan leaves lots of freed scratch memory; hand it back to the system.
            unsafe { libc::malloc_trim(0) };
            busy.store(false, Ordering::SeqCst);
            let _ = tx.send_blocking(Msg::Indexed);
        });
    }

    fn refresh(&self) {
        let query = self.entry.text().to_string();
        let index = self.index.read().map(|i| i.clone()).unwrap_or_else(|_| Arc::new(Index::empty()));
        let hits = if query.trim().is_empty() { Vec::new() } else { index.search(&query, MAX_RESULTS) };

        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        let home = home();
        for hit in &hits {
            self.list.append(&make_row(hit, &home));
        }
        if let Some(first) = self.list.row_at_index(0) {
            self.list.select_row(Some(&first));
        }
        self.list.set_visible(!hits.is_empty());

        let status = if query.trim().is_empty() {
            if index.len() == 0 { "Indexing your disk…".to_string() } else { format!("Type to search {} files", group(index.len())) }
        } else if hits.is_empty() {
            if index.len() == 0 { "Indexing your disk…".to_string() } else { format!("No files match “{}”", query.trim()) }
        } else {
            String::new()
        };
        self.status.set_text(&status);
        self.status.set_visible(!status.is_empty());
        *self.hits.borrow_mut() = hits;
    }

    fn move_selection(&self, delta: i32) {
        let count = self.hits.borrow().len() as i32;
        if count == 0 {
            return;
        }
        let cur = self.list.selected_row().map(|r| r.index()).unwrap_or(0);
        let next = (cur + delta).clamp(0, count - 1);
        if let Some(row) = self.list.row_at_index(next) {
            self.list.select_row(Some(&row));
            row.grab_focus();
            self.entry.grab_focus_without_selecting();
        }
    }

    /// Opens a terminal in the selected folder, or in the folder holding the selected file.
    fn open_terminal(&self, row: i32) {
        let dir = {
            let hits = self.hits.borrow();
            let Some(hit) = hits.get(row.max(0) as usize) else { return };
            if hit.is_dir { hit.path.clone() } else { hit.path.parent().unwrap_or(Path::new("/")).to_path_buf() }
        };
        self.hide();
        let mut dir_arg = std::ffi::OsString::from("--dir=");
        dir_arg.push(&dir);
        spawn_detached(&["uwsm-app".into(), "--".into(), "xdg-terminal-exec".into(), dir_arg]);
    }

    fn open(&self, row: i32, reveal: bool) {
        let target = {
            let hits = self.hits.borrow();
            let Some(hit) = hits.get(row.max(0) as usize) else { return };
            if reveal { hit.path.parent().unwrap_or(Path::new("/")).to_path_buf() } else { hit.path.clone() }
        };
        self.hide();
        launch(&target);
    }
}

/// Text and code files open in Neovim inside the default terminal; everything
/// else (folders, PDFs, images, videos, ...) opens with its default app.
fn launch(path: &Path) {
    let mut cmd: Vec<std::ffi::OsString> = vec!["uwsm-app".into(), "--".into()];
    if is_text_file(path) {
        cmd.extend(["xdg-terminal-exec".into(), "nvim".into(), "--".into(), path.into()]);
    } else {
        cmd.extend(["xdg-open".into(), path.into()]);
    }
    spawn_detached(&cmd);
}

/// Runs `uwsm-app -- <command>` (or the bare command if uwsm-app is missing)
/// and reaps it in the background.
fn spawn_detached(cmd: &[std::ffi::OsString]) {
    let child = std::process::Command::new(&cmd[0])
        .args(&cmd[1..])
        .stdin(std::process::Stdio::null())
        .spawn()
        .or_else(|_| std::process::Command::new(&cmd[2]).args(&cmd[3..]).spawn());
    if let Ok(mut child) = child {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn is_text_file(path: &Path) -> bool {
    use std::io::Read;
    if !path.is_file() {
        return false;
    }
    let mut head = Vec::with_capacity(4096);
    if let Ok(f) = std::fs::File::open(path) {
        let _ = f.take(4096).read_to_end(&mut head);
    }
    if head.is_empty() {
        return true; // empty file: open it in the editor to write into
    }
    let (ctype, _) = gio::content_type_guess(Some(path), Some(&head[..]));
    if gio::content_type_is_a(&ctype, "text/plain") {
        return true;
    }
    // Unknown types (no extension, odd names): plain text if it has no NUL bytes
    // and reads as UTF-8 (allowing a character cut off at the 4 KB boundary).
    let unknown = gio::content_type_is_unknown(&ctype) || ctype.as_str() == "application/octet-stream";
    unknown
        && !head.contains(&0)
        && match std::str::from_utf8(&head) {
            Ok(_) => true,
            Err(e) => e.error_len().is_none(),
        }
}

#[cfg(test)]
mod tests {
    use super::is_text_file;
    use std::path::Path;

    #[test]
    fn picks_editor_for_text_only() {
        let dir = std::env::temp_dir().join(format!("filesearch-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let w = |name: &str, data: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, data).unwrap();
            p
        };
        assert!(is_text_file(&w("notes.md", b"# hi")));
        assert!(is_text_file(&w("main.rs", b"fn main() {}")));
        assert!(is_text_file(&w("config.json", b"{}")));
        assert!(is_text_file(&w("Makefile", b"all:\n\techo hi\n")));
        assert!(is_text_file(&w("empty", b"")));
        assert!(!is_text_file(&w("doc.pdf", b"%PDF-1.7\n\x00\x01binary")));
        assert!(!is_text_file(&w("pic.png", b"\x89PNG\r\n\x1a\n\x00\x00")));
        assert!(!is_text_file(&w("blob", b"\x00\x01\x02\x03")));
        assert!(!is_text_file(&dir));
        assert!(is_text_file(Path::new("/etc/pacman.conf")));
        assert!(!is_text_file(Path::new("/usr/bin/ls")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

fn group(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn make_row(hit: &Hit, home: &Path) -> gtk::ListBoxRow {
    let icon = if hit.is_dir {
        gio::ThemedIcon::new("folder").upcast::<gio::Icon>()
    } else {
        let (ctype, _) = gio::content_type_guess(Some(&hit.path), None);
        gio::content_type_get_icon(&ctype)
    };
    let image = gtk::Image::from_gicon(&icon);
    image.set_pixel_size(28);

    let name = gtk::Label::new(Some(&hit.name));
    name.add_css_class("name");
    name.set_xalign(0.0);
    name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);

    let parent = hit.path.parent().unwrap_or(Path::new("/"));
    let dir_text = match parent.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => parent.display().to_string(),
    };
    let dir = gtk::Label::new(Some(&dir_text));
    dir.add_css_class("dir");
    dir.set_xalign(0.0);
    dir.set_ellipsize(gtk::pango::EllipsizeMode::Middle);

    let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
    text.set_hexpand(true);
    text.append(&name);
    text.append(&dir);

    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    hbox.append(&image);
    hbox.append(&text);

    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&hbox));
    row.set_focusable(false);
    row
}

fn connect_signals(ui: &Rc<Ui>) {
    {
        let ui2 = ui.clone();
        ui.entry.connect_changed(move |_| ui2.refresh());
    }
    {
        let ui2 = ui.clone();
        ui.list.connect_row_activated(move |_, row| ui2.open(row.index(), false));
    }
    {
        let ui2 = ui.clone();
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(move |_, key, _, mods| {
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            match key {
                gdk::Key::Escape => {
                    if ui2.entry.text().is_empty() { ui2.hide() } else { ui2.entry.set_text("") }
                }
                gdk::Key::Down => ui2.move_selection(1),
                gdk::Key::Up => ui2.move_selection(-1),
                gdk::Key::Tab | gdk::Key::ISO_Left_Tab => {
                    let row = ui2.list.selected_row().map(|r| r.index()).unwrap_or(0);
                    ui2.open_terminal(row);
                }
                gdk::Key::n if ctrl => ui2.move_selection(1),
                gdk::Key::p if ctrl => ui2.move_selection(-1),
                gdk::Key::Page_Down => ui2.move_selection(VISIBLE_ROWS - 1),
                gdk::Key::Page_Up => ui2.move_selection(-(VISIBLE_ROWS - 1)),
                gdk::Key::Return | gdk::Key::KP_Enter => {
                    let row = ui2.list.selected_row().map(|r| r.index()).unwrap_or(0);
                    ui2.open(row, ctrl);
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        ui.window.add_controller(keys);
    }
    {
        // Clicking the dimmed area outside the card closes the popup.
        let ui2 = ui.clone();
        let click = gtk::GestureClick::new();
        click.connect_pressed(move |_, _, x, y| {
            let inside = ui2
                .card
                .compute_bounds(&ui2.window)
                .map(|b| b.contains_point(&gtk::graphene::Point::new(x as f32, y as f32)))
                .unwrap_or(true);
            if !inside {
                ui2.hide();
            }
        });
        ui.window.add_controller(click);
    }
}
