//! GTK4 front end.
//!
//! GTK is used for its text stack. egui maps codepoints through a font's
//! `cmap`: it does no shaping and no bidi, which renders Hebrew with isolated
//! letterforms and puts embedded numbers in the wrong place. Pango does both
//! correctly, so every piece of note text goes through `GtkTextView` rather
//! than a hand-drawn label.
//!
//! # How widgets relate to state
//!
//! The tree is built once and then *patched*: [`Ui::sync`] compares each piece
//! of state with what the widget already shows and writes only what differs.
//! Nothing is torn down while the user is looking at it.
//!
//! The earlier design rebuilt the whole tree whenever a fingerprint of the
//! state changed. That destroyed the widget the user was working in: the caret
//! was lost on every keystroke, focus fell to nothing, a click could land on a
//! button that had just been removed, and signal handlers fired by the rebuild
//! re-entered it. Persistent widgets remove that whole class of bug at once.
//!
//! # Threading
//!
//! One thread. `App` sits behind a `RefCell`, and a signal handler can fire
//! while that cell is borrowed — GTK writes widget state from inside `sync`,
//! and writing a widget can emit a signal. Handlers therefore use
//! `try_borrow` and drop the action rather than panic across the `extern "C"`
//! boundary, where a panic aborts the process instead of unwinding.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;

use crate::app::App;
use crate::config::{self, Command, FocusLoss};
use crate::hotkey::HotkeySpec;
use crate::model::Direction;
use crate::ui::{self, Action, View};

// Page names in the stack. One name per [`View`], so switching views is a
// single call with no table to keep in step.
const PAGE_CHOOSER: &str = "chooser";
const PAGE_EDITOR: &str = "editor";
const PAGE_LIBRARY: &str = "library";
const PAGE_SETTINGS: &str = "settings";

fn page_name(view: View) -> &'static str {
    match view {
        View::Chooser => PAGE_CHOOSER,
        View::Editor => PAGE_EDITOR,
        View::Library => PAGE_LIBRARY,
        View::Settings => PAGE_SETTINGS,
    }
}

// ---- the shared context ----------------------------------------------------

/// Everything a signal handler needs, without itself being a widget.
///
/// Handlers hold an `Rc<Ctx>` rather than an `Rc<Ui>` so that pages can be
/// built before the `Ui` that owns them exists; `ui` is filled in once the
/// `Ui` is constructed.
pub struct Ctx {
    app: Rc<RefCell<App>>,
    ui: RefCell<Weak<Ui>>,
    /// True while the UI is writing state into widgets, so the signals that
    /// write emits are not read as user input.
    quiet: Cell<u32>,
}

/// Marks a scope as a programmatic write. Nested scopes are counted, so an
/// inner restore cannot clear the flag while an outer one still needs it.
struct Quiet<'a>(&'a Cell<u32>);

impl Drop for Quiet<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

impl Ctx {
    fn state(&self) -> std::cell::Ref<'_, App> {
        self.app.borrow()
    }

    fn is_quiet(&self) -> bool {
        self.quiet.get() > 0
    }

    fn quiet(&self) -> Quiet<'_> {
        self.quiet.set(self.quiet.get() + 1);
        Quiet(&self.quiet)
    }

    fn ui(&self) -> Option<Rc<Ui>> {
        self.ui.borrow().upgrade()
    }

    /// Redraw from the current state.
    fn refresh(&self) {
        if let Some(ui) = self.ui() {
            ui.sync();
        }
    }

    /// Apply a user action, then redraw.
    ///
    /// GTK calls signal handlers across an `extern "C"` boundary, where a
    /// panic cannot unwind — it aborts the process. The guard turns a widget
    /// bug into a log line instead of a dead daemon, and deliberately does not
    /// touch the tree afterwards: tearing widgets down from inside a handler
    /// re-enters GTK and can panic a second time, at which point there is no
    /// unwinding left to do.
    fn act(&self, a: Action) {
        if std::env::var_os("BATNOTES_DEBUG_UI").is_some() {
            eprintln!("batnotes: act {a:?}");
        }
        let focus_search = matches!(a, Action::FocusSearch);
        let focus_name = matches!(a, Action::Rename);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.app.borrow_mut().dispatch(a)
        }));
        if let Err(payload) = outcome {
            eprintln!("batnotes: a widget handler panicked; recovered: {}", panic_text(&payload));
            return;
        }
        if let Some(ui) = self.ui() {
            ui.sync();
            if focus_search {
                ui.library.focus_search();
            }
            if focus_name {
                ui.editor.focus_name();
            }
        }
    }
}

// ---- the window ------------------------------------------------------------

pub struct Ui {
    ctx: Rc<Ctx>,
    window: gtk4::Window,

    /// Painted CSS, reloaded only when the palette changes.
    style: gtk4::CssProvider,
    painted_theme: Cell<Option<config::Theme>>,

    /// `.root` is the card; the overlay holds what floats above it (the toast
    /// and the delete confirmation).
    overlay: gtk4::Overlay,
    root: gtk4::Box,
    stack: gtk4::Stack,
    banners: Banners,
    prompt: PromptBar,
    hints: gtk4::Box,
    hints_signature: RefCell<String>,
    toast: gtk4::Label,
    toast_shown: RefCell<Option<String>>,
    confirm: Confirm,

    chooser: ChooserPage,
    editor: EditorPage,
    library: LibraryPage,
    settings: SettingsPage,

    /// The view currently on screen, so a switch — not every tick — is what
    /// resizes the window and moves the caret.
    shown_view: Cell<Option<View>>,
    /// Set while we are deliberately moving focus, so the focus-out handler
    /// does not mistake our own move for the user clicking away.
    refocus: Cell<bool>,
}

/// `window` is moved in and kept: GTK must not collect the only reference to
/// the overlay's window while the daemon is still running.
pub fn build(app: App, window: gtk4::Window) -> Rc<Ui> {
    let ctx = Rc::new(Ctx {
        app: Rc::new(RefCell::new(app)),
        ui: RefCell::new(Weak::new()),
        quiet: Cell::new(0),
    });

    let chooser = ChooserPage::build(&ctx);
    let editor = EditorPage::build(&ctx);
    let library = LibraryPage::build(&ctx);
    let settings = SettingsPage::build(&ctx);

    // No transition between pages: the window is one card, and a crossfade
    // inside it reads as a flicker rather than as motion.
    let stack = gtk4::Stack::new();
    stack.set_transition_type(gtk4::StackTransitionType::None);
    // Each page sizes itself. A homogeneous stack reports the widest page as
    // the size of every page, so the small capture window opened as wide as
    // the settings screen.
    stack.set_hhomogeneous(false);
    stack.set_vhomogeneous(false);
    stack.set_vexpand(true);
    stack.add_named(&chooser.root, Some(PAGE_CHOOSER));
    stack.add_named(&editor.root, Some(PAGE_EDITOR));
    stack.add_named(&library.root, Some(PAGE_LIBRARY));
    stack.add_named(&settings.root, Some(PAGE_SETTINGS));

    let hints = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
    hints.add_css_class("hintbar");

    let banners = Banners::build(&ctx);
    let prompt = PromptBar::build(&ctx);

    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    root.add_css_class("root");
    root.append(&banners.root);
    root.append(&stack);
    root.append(&prompt.root);
    root.append(&hints);

    // The toast and the delete confirmation float over the card rather than
    // taking part in its layout, so showing one does not reflow the page.
    let toast = gtk4::Label::new(None);
    toast.add_css_class("toast");
    toast.set_halign(gtk4::Align::Center);
    toast.set_valign(gtk4::Align::End);
    toast.set_margin_bottom(18);
    toast.set_visible(false);

    let confirm = Confirm::build(&ctx);

    let overlay = gtk4::Overlay::new();
    overlay.set_child(Some(&root));
    overlay.add_overlay(&toast);
    overlay.set_measure_overlay(&toast, false);
    overlay.add_overlay(&confirm.root);
    overlay.set_measure_overlay(&confirm.root, false);

    let ui = Rc::new(Ui {
        ctx: ctx.clone(),
        window,
        overlay: overlay.clone(),
        style: gtk4::CssProvider::new(),
        painted_theme: Cell::new(None),
        root,
        stack,
        banners,
        prompt,
        hints,
        hints_signature: RefCell::new(String::new()),
        toast,
        toast_shown: RefCell::new(None),
        confirm,
        chooser,
        editor,
        library,
        settings,
        shown_view: Cell::new(None),
        refocus: Cell::new(false),
    });


    *ctx.ui.borrow_mut() = Rc::downgrade(&ui);
    ui.init();
    ui
}

impl Ui {
    fn init(self: &Rc<Self>) {
        let w = &self.window;
        w.set_title(Some("batnotes"));
        // A titlebar and square corners are what made this read as a dialog
        // instead of something that floats above your work.
        w.set_decorated(false);
        // An undecorated toplevel will map but never take keyboard focus, so
        // every binding silently did nothing.
        w.set_focusable(true);
        w.set_can_focus(true);
        // Keep the overlay above ordinary windows without becoming a panel
        // that steals input from whatever the user is actually doing.
        w.set_modal(false);
        w.set_resizable(true);
        w.set_visible(false);

        if let Some(display) = gdk::Display::default() {
            gtk4::style_context_add_provider_for_display(
                &display,
                &self.style,
                gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
        self.paint();

        self.root.set_spacing(0);
        w.set_child(Some(&self.overlay));

        self.clone().wire_keys();
        self.clone().wire_focus();
        self.sync();
    }

    // ---- window control -------------------------------------------------

    /// Capture wants a small surface; reviewing needs room for a list. One
    /// large window for both means a jot takes more of the screen than a jot
    /// should, which is itself a distraction.
    fn apply_size(&self, view: View) {
        let (w, h) = match view {
            View::Chooser => (640, 440),
            View::Editor => (640, 520),
            View::Library | View::Settings => (700, 600),
        };
        self.window.set_default_size(w, h);
    }

    pub fn show(&self) {
        self.window.present();
        // present() asks the compositor for focus; asking the window as well
        // covers the case where it is already mapped and merely re-shown.
        self.window.grab_focus();

        // Re-assert keep-above every time the overlay opens. Wayland clients
        // cannot set this themselves, so the compositor has to be asked again
        // — and only *after* the surface is mapped, because the script walks
        // the list of existing windows. Once mapped, the compositor may still
        // be catching up, hence the second attempt.
        if self.ctx.state().config.keep_above {
            crate::platform::apply_keep_above("batnotes");
            glib::timeout_add_local_once(Duration::from_millis(250), || {
                crate::platform::apply_keep_above("batnotes");
            });
        }
    }

    pub fn hide(&self) {
        self.window.set_visible(false);
    }

    pub fn is_visible(&self) -> bool {
        self.window.is_visible()
    }

    /// A first launch that was asked for with `--show` or `--show-notes`.
    ///
    /// A second launch hands the request to the running copy over the socket;
    /// the first copy has to honour its own arguments, or `batnotes --show`
    /// from a cold start opens nothing and reads as a broken app.
    pub fn first_launch(&self, kind: crate::hotkey::ShowRequest) {
        {
            let mut app = self.ctx.app.borrow_mut();
            match kind {
                crate::hotkey::ShowRequest::Toggle => app.show(),
                crate::hotkey::ShowRequest::Library => app.show_library(),
            }
        }
        self.tick();
    }

    /// Called on a timer by the bootstrap so the daemon keeps ticking while
    /// hidden, which is what lets the hotkey show it again.
    pub fn tick(&self) {
        {
            let mut app = self.ctx.app.borrow_mut();
            app.pump();
        }
        let visible = self.ctx.state().visible;
        if visible && !self.window.is_visible() {
            self.show();
        } else if !visible && self.window.is_visible() {
            self.hide();
        }
        self.sync();
    }

    // ---- state → widgets -------------------------------------------------

    /// Bring every widget in the window up to date with the application state.
    ///
    /// Runs on the tick as well as after every action, so it is written to be
    /// cheap when nothing changed: each page compares against what it last
    /// applied and returns early.
    fn sync(&self) {
        let (view, toast, warning, error, prompt, confirm) = {
            let a = self.ctx.state();
            (
                a.view,
                a.toast.as_ref().map(|(m, _)| m.clone()),
                a.config_warning.clone(),
                a.storage_error.clone(),
                a.prompt.clone(),
                a.confirm_delete.clone(),
            )
        };

        self.paint();
        self.banners.sync(&self.ctx, error.as_deref(), warning.as_deref());
        self.prompt.sync(&self.ctx, prompt.as_deref());
        if self.confirm.sync(&self.ctx, confirm.as_deref()) {
            // The keyboard goes with the question and comes back to the list
            // when it is answered.
            self.refocus.set(true);
            match confirm {
                Some(_) => self.confirm.focus(),
                None if view == View::Library => self.library.focus_list(),
                None if view == View::Editor => self.editor.focus(),
                None => {}
            }
        }
        self.sync_toast(toast.as_deref());

        self.chooser.sync(&self.ctx);
        self.editor.sync(&self.ctx);
        self.library.sync(&self.ctx);
        self.settings.sync(&self.ctx);

        self.sync_view(view);
        self.sync_hints();
    }

    fn sync_toast(&self, message: Option<&str>) {
        let want = message.map(|m| m.to_string());
        if *self.toast_shown.borrow() == want {
            return;
        }
        set_text(&self.toast, message.unwrap_or(""));
        set_visible(&self.toast, message.is_some());
        *self.toast_shown.borrow_mut() = want;
    }

    /// Switching views is the only thing that resizes the window or moves the
    /// caret — doing it from the tick would fight the user's own focus.
    fn sync_view(&self, view: View) {
        if self.shown_view.get() == Some(view) {
            return;
        }
        self.shown_view.set(Some(view));
        self.stack.set_visible_child_name(page_name(view));
        self.apply_size(view);
        if std::env::var_os("BATNOTES_DEBUG_UI").is_some() {
            eprintln!("batnotes: view={view:?} stack={:?}", self.stack.visible_child_name());
        }
        // D23: focus lands somewhere usable on every view change, and never on
        // nothing.
        match view {
            View::Editor => {
                self.refocus.set(true);
                self.editor.focus();
            }
            View::Library => self.library.focus_list(),
            View::Chooser => {
                self.refocus.set(true);
                self.chooser.focus();
            }
            View::Settings => {
                self.refocus.set(true);
                self.settings.focus_tab();
            }
        }
    }

    /// The legend along the bottom. Rebuilt only when its contents change,
    /// which is never while typing.
    fn sync_hints(&self) {
        let (signature, rows) = {
            let a = self.ctx.state();
            let mut rows: Vec<(String, String)> = Vec::new();
            for h in a.hints() {
                match (h.cmd, h.literal) {
                    (Some(cmd), _) => rows.push((a.config.binding(cmd), h.label.to_string())),
                    (None, Some(k)) => rows.push((k.to_string(), h.label.to_string())),
                    _ => {}
                }
            }
            let signature = format!("{view:?}|{rows:?}", view = a.view);
            (signature, rows)
        };
        if *self.hints_signature.borrow() == signature {
            return;
        }
        *self.hints_signature.borrow_mut() = signature;

        while let Some(c) = self.hints.first_child() {
            self.hints.remove(&c);
        }
        // Nothing worth saying: an empty bordered strip at the bottom of the
        // window is worse than no strip at all.
        set_class(&self.hints, "hintbar-empty", rows.is_empty());
        for (key, label) in rows {
            self.hints.append(&keycap(&key));
            let l = gtk4::Label::new(Some(&label));
            l.add_css_class("hintlabel");
            l.set_valign(gtk4::Align::Center);
            self.hints.append(&l);
        }
    }

    /// Reload the stylesheet when the theme changes. Everything else the
    /// sheet draws comes from the palette in the config, which only the theme
    /// can change at runtime.
    fn paint(&self) {
        let theme = self.ctx.state().config.theme;
        if self.painted_theme.get() == Some(theme) {
            return;
        }
        self.painted_theme.set(Some(theme));
        self.style.load_from_data(&self.css());
    }
}

// ---- shared furniture ------------------------------------------------------

/// A button whose label carries the key that also triggers it.
///
/// Pasting the key into the label text produced things like "Delete Del" and
/// "⚙ Ctrl ," — the reader cannot tell the action from its shortcut. The key
/// is a separate chip, and it is refreshed when a binding changes.
struct KeyButton {
    button: gtk4::Button,
    text: gtk4::Label,
    key: gtk4::Label,
    cmd: Command,
}

impl KeyButton {
    fn build(ctx: &Rc<Ctx>, text: &str, cmd: Command, style: &str) -> KeyButton {
        let key = ui::pretty_key(&ctx.state().config.binding(cmd));
        let button = gtk4::Button::new();
        button.add_css_class(style);
        let inner = gtk4::Box::new(gtk4::Orientation::Horizontal, 7);
        let label = gtk4::Label::new(Some(text));
        label.add_css_class("btn-text");
        inner.append(&label);
        let chip = keycap(&key);
        inner.append(&chip);
        button.set_child(Some(&inner));
        KeyButton { button, text: label, key: chip, cmd }
    }

    fn on_click(&self, ctx: &Rc<Ctx>, f: impl Fn(&Ctx) + 'static) {
        let ctx = ctx.clone();
        self.button.connect_clicked(move |_| f(&ctx));
    }

    fn set_text(&self, s: &str) {
        set_text(&self.text, s);
    }

    fn set_visible(&self, v: bool) {
        set_visible(&self.button, v);
    }

    fn sync(&self, cfg: &config::Config) {
        set_text(&self.key, &ui::pretty_key(&cfg.binding(self.cmd)));
    }
}

/// The header every view shares: where you are, how to get back, how to
/// leave, and the key for each.
///
/// One shape for all of them. A control that appears in one view and not
/// another is a control you have to go looking for.
struct Chrome {
    root: gtk4::Box,
    back: Option<KeyButton>,
    settings: gtk4::Button,
    close: gtk4::Button,
}

impl Chrome {
    fn build(ctx: &Rc<Ctx>, title: &str, show_back: bool) -> Chrome {
        let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);

        let back = if show_back {
            let b = KeyButton::build(ctx, "\u{2190}  Back", Command::Back, "ghost");
            b.button.set_tooltip_text(Some("Return to the previous view"));
            b.on_click(ctx, |c| c.act(Action::Back));
            bar.append(&b.button);
            Some(b)
        } else {
            None
        };

        let name = gtk4::Label::new(Some(title));
        name.add_css_class("brand");
        name.set_xalign(0.0);
        name.set_hexpand(true);
        name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        bar.append(&name);

        let settings = gtk4::Button::with_label("\u{2699}");
        settings.add_css_class("flat");
        settings.set_valign(gtk4::Align::Center);
        settings.connect_clicked({
            let ctx = ctx.clone();
            move |_| ctx.act(Action::OpenSettings)
        });
        bar.append(&settings);

        let close = gtk4::Button::with_label("\u{2715}");
        close.add_css_class("flat");
        close.set_valign(gtk4::Align::Center);
        close.connect_clicked({
            let ctx = ctx.clone();
            move |_| ctx.act(Action::Close)
        });
        bar.append(&close);

        Chrome { root: bar, back, settings, close }
    }

    fn sync(&self, cfg: &config::Config) {
        if let Some(b) = &self.back {
            b.sync(cfg);
        }
        // The gear is an icon, not a sentence. Its binding lives in the
        // tooltip; the hint bar spells out what the buttons cannot say.
        self.settings.set_tooltip_text(Some(&format!(
            "Settings ({})",
            ui::pretty_key(&cfg.binding(Command::Settings))
        )));
        self.close.set_tooltip_text(Some(&format!(
            "Close ({})",
            ui::pretty_key(&cfg.binding(Command::Invoke))
        )));
    }
}

/// A row of options where the current one is visible alongside the others.
///
/// The previous control was a `Stack` holding only the selected child, so the
/// only option on screen was the one already in effect — you could change the
/// value but never see what the alternatives were.
struct Segmented {
    root: gtk4::Box,
    buttons: Vec<gtk4::ToggleButton>,
}

impl Segmented {
    fn build(ctx: &Rc<Ctx>, labels: &[&str], pick: impl Fn(usize) -> Action + 'static) -> Segmented {
        let root = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        root.add_css_class("segmented");
        let pick = Rc::new(pick);
        let mut buttons = Vec::new();
        for (i, label) in labels.iter().enumerate() {
            let b = gtk4::ToggleButton::with_label(label);
            b.add_css_class("segment");
            b.connect_clicked({
                let ctx = ctx.clone();
                let pick = pick.clone();
                move |_| ctx.act(pick(i))
            });
            root.append(&b);
            buttons.push(b);
        }
        Segmented { root, buttons }
    }

    /// Mark one option as the current value. Written straight onto the class
    /// and the toggle state, so it cannot be mistaken for a click.
    fn set(&self, active: usize) {
        for (i, b) in self.buttons.iter().enumerate() {
            let on = i == active;
            set_class(b, "on", on);
            if b.is_active() != on {
                b.set_active(on);
            }
        }
    }
}

/// A dismissible message.
///
/// Errors and warnings used to be recorded in the app state and then never
/// drawn, which made a failed save look exactly like a successful one. The bar
/// now exists once and is shown or hidden, so the page below it does not jump
/// when a message appears.
struct Notice {
    root: gtk4::Box,
    label: gtk4::Label,
}

impl Notice {
    fn build(ctx: &Rc<Ctx>, style: &str, dismiss: Action) -> Notice {
        let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        bar.add_css_class("notice");
        bar.add_css_class(style);
        let label = gtk4::Label::new(None);
        label.add_css_class("notice-text");
        label.set_wrap(true);
        label.set_xalign(0.0);
        label.set_hexpand(true);
        bar.append(&label);

        let x = gtk4::Button::with_label("\u{2715}");
        x.add_css_class("flat");
        x.set_valign(gtk4::Align::Start);
        x.set_tooltip_text(Some("Dismiss"));
        x.connect_clicked({
            let ctx = ctx.clone();
            move |_| ctx.act(dismiss.clone())
        });
        bar.append(&x);
        bar.set_visible(false);
        Notice { root: bar, label }
    }

    fn show(&self, text: Option<&str>) {
        match text {
            Some(t) => {
                set_text(&self.label, t);
                set_visible(&self.root, true);
            }
            None => set_visible(&self.root, false),
        }
    }
}

struct Banners {
    root: gtk4::Box,
    error: Notice,
    warning: Notice,
}

impl Banners {
    fn build(ctx: &Rc<Ctx>) -> Banners {
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let error = Notice::build(ctx, "banner-danger", Action::DismissError);
        let warning = Notice::build(ctx, "banner-warn", Action::DismissWarning);
        root.append(&error.root);
        root.append(&warning.root);
        Banners { root, error, warning }
    }

    fn sync(&self, _ctx: &Rc<Ctx>, error: Option<&str>, warning: Option<&str>) {
        self.error.show(error);
        self.warning.show(warning);
    }
}

/// Unsaved-changes guard. Non-modal by design: it must not read as an error,
/// because the user is mid-thought.
struct PromptBar {
    root: gtk4::Box,
    label: gtk4::Label,
    save: gtk4::Button,
    shown: RefCell<Option<String>>,
}

impl PromptBar {
    fn build(ctx: &Rc<Ctx>) -> PromptBar {
        let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        bar.add_css_class("banner-warn");

        let label = gtk4::Label::new(None);
        label.set_wrap(true);
        label.set_xalign(0.0);
        label.set_hexpand(true);
        bar.append(&label);

        let button = |text: &str, style: &str, act: Action| {
            let b = gtk4::Button::with_label(text);
            b.add_css_class(style);
            b.connect_clicked({
                let ctx = ctx.clone();
                move |_| ctx.act(act.clone())
            });
            bar.append(&b);
            b
        };
        let save = button("Save & close", "primary", Action::PromptAction(ui::PROMPT_SAVE_CLOSE.into()));
        button("Discard", "ghost", Action::PromptAction(ui::PROMPT_DISCARD.into()));
        button("Keep writing", "ghost", Action::PromptAction(ui::PROMPT_STAY.into()));

        bar.set_visible(false);
        PromptBar { root: bar, label, save, shown: RefCell::new(None) }
    }

    fn sync(&self, _ctx: &Rc<Ctx>, prompt: Option<&str>) {
        let shown = self.shown.borrow().clone();
        if shown.as_deref() == prompt {
            return;
        }
        *self.shown.borrow_mut() = prompt.map(|p| p.to_string());
        let Some(which) = prompt else {
            self.root.set_visible(false);
            return;
        };
        // Two prompts share the bar: leaving the overlay, and abandoning an
        // edit. They differ in the sentence and in what the primary button
        // promises, and in nothing else.
        let (text, save) = if which == ui::PROMPT_FOCUS {
            (
                "Unsaved changes \u{2014} the overlay stays open so you don't lose capture.",
                "Save & close",
            )
        } else {
            ("Discard these changes?", "Save instead")
        };
        set_text(&self.label, text);
        self.save.set_label(save);
        self.root.set_visible(true);
    }
}

/// Delete confirmation, drawn over the current view inside the overlay.
///
/// A separate window can land behind the overlay and, with no always-on-top,
/// would never be seen.
struct Confirm {
    root: gtk4::Box,
    body: gtk4::Label,
    /// The safe answer, and the thing that holds the keyboard while the
    /// question is on screen. Enter used to reach the list behind it.
    keep: gtk4::Button,
    shown: RefCell<Option<(String, String)>>,
}

impl Confirm {
    fn build(ctx: &Rc<Ctx>) -> Confirm {
        let layer = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        layer.set_vexpand(true);
        layer.set_hexpand(true);
        layer.add_css_class("scrim");

        let panel = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        panel.add_css_class("confirm-panel");
        panel.set_halign(gtk4::Align::Center);
        // A `Box` centres along its cross axis only, so vertical centring
        // needs spacers on either side. `valign` alone left the panel pinned
        // to the top of the window.
        let top_gap = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        top_gap.set_vexpand(true);
        let bottom_gap = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        bottom_gap.set_vexpand(true);

        let heading = gtk4::Label::new(Some("Delete this note?"));
        heading.add_css_class("dialog-title");
        heading.set_xalign(0.0);
        panel.append(&heading);

        let body = gtk4::Label::new(None);
        body.add_css_class("subtitle");
        body.set_wrap(true);
        body.set_xalign(0.0);
        // Without a width limit the label reports the whole sentence as its
        // natural width, so the panel widened the dialog instead of wrapping
        // the text inside it.
        body.set_max_width_chars(44);
        panel.append(&body);

        let buttons = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        buttons.set_halign(gtk4::Align::End);

        let keep = gtk4::Button::with_label("Keep it");
        keep.add_css_class("ghost");
        keep.connect_clicked({
            let ctx = ctx.clone();
            move |_| ctx.act(Action::DismissConfirm)
        });
        buttons.append(&keep);

        let del = gtk4::Button::with_label("Delete file");
        del.add_css_class("danger");
        del.connect_clicked({
            let ctx = ctx.clone();
            move |_| {
                // Read the target at click time: the confirmation survives
                // state changes, so an id captured at build time could be
                // stale by the time the button is pressed.
                let id = ctx.state().confirm_delete.clone();
                if let Some(id) = id {
                    ctx.act(Action::ConfirmDeleteAccepted(id));
                }
            }
        });
        buttons.append(&del);

        panel.append(&buttons);
        layer.append(&top_gap);
        layer.append(&panel);
        layer.append(&bottom_gap);
        layer.set_visible(false);
        Confirm { root: layer, body, keep, shown: RefCell::new(None) }
    }

    fn focus(&self) {
        self.keep.grab_focus();
    }

    /// True when the question appeared or went away, so the caller knows to
    /// move the keyboard with it.
    fn sync(&self, ctx: &Rc<Ctx>, id: Option<&str>) -> bool {
        let some = id.map(|i| {
            let title = ctx
                .state()
                .index
                .get(i)
                .map(|d| d.title.as_str().to_string())
                .unwrap_or_else(|| "this note".to_string());
            (i.to_string(), title)
        });
        if *self.shown.borrow() == some {
            return false;
        }
        let visible = some.is_some();
        *self.shown.borrow_mut() = some.clone();
        if let Some((_, title)) = some {
            set_text(
                &self.body,
                &format!(
                    "\u{201c}{title}\u{201d} will be removed from disk. This cannot be undone."
                ),
            );
        }
        set_visible(&self.root, visible);
        true
    }
}

/// A padded content column. The card keeps the rounded corners; the content
/// stays clear of them.
fn page() -> gtk4::Box {
    let b = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    b.set_margin_top(22);
    b.set_margin_bottom(18);
    b.set_margin_start(28);
    b.set_margin_end(28);
    b
}

// ---- chooser ---------------------------------------------------------------

/// The opening screen. Two choices, no more: capture something, or go look at
/// what you already have. One hotkey can only mean one thing, and the point of
/// the overlay is to get out of the way again.
struct ChooserPage {
    root: gtk4::Box,
    /// The first choice, so a view change can put the keyboard on it.
    first: gtk4::Button,
    heading: gtk4::Label,
    detail: gtk4::Label,
    new_key: gtk4::Label,
    lib_key: gtk4::Label,
    close_key: gtk4::Label,
    signature: RefCell<String>,
}

impl ChooserPage {
    fn build(ctx: &Rc<Ctx>) -> ChooserPage {
        let (dir, close_key, detail_text) = {
            let a = ctx.state();
            (
                a.config.default_direction,
                a.config.binding(Command::Invoke),
                chooser_detail(&a),
            )
        };

        let col = page();

        let over = gtk4::Label::new(Some("CAPTURE OR REVIEW"));
        over.add_css_class("overline");
        over.set_xalign(0.0);
        col.append(&over);

        let heading = gtk4::Label::new(Some("What do you want to do?"));
        heading.add_css_class("display");
        heading.set_xalign(0.0);
        set_direction(&heading, dir);
        col.append(&heading);

        let sub = gtk4::Label::new(Some(
            "Notes are plain text files on disk. Nothing leaves this machine.",
        ));
        sub.add_css_class("lede");
        sub.set_xalign(0.0);
        sub.set_wrap(true);
        col.append(&sub);

        let gap = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        gap.set_margin_top(14);
        col.append(&gap);

        // Deliberately a list, not a grid of tiles: a list reads as a menu you
        // can move through, which is faster than hunting for the right tile.
        let (new_row, new_chip, _) = choice_row(
            ctx,
            "\u{270f}",
            "New note",
            "Blank page, cursor ready. Type, save, gone.",
            Action::NewNote,
        );
        col.append(&new_row);
        let (lib_row, lib_chip, detail) = choice_row(
            ctx,
            "\u{25a6}",
            "My notes",
            &detail_text,
            Action::OpenLibrary,
        );
        col.append(&lib_row);

        let foot = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        let hint = gtk4::Label::new(Some("Press"));
        let hint2 = gtk4::Label::new(Some("any time to dismiss"));
        for l in [&hint, &hint2] {
            l.add_css_class("chooser-foot");
            l.set_xalign(0.0);
        }
        let close_key_label = keycap(&ui::pretty_key(&close_key));
        hint.set_hexpand(true);
        foot.append(&hint);
        foot.append(&close_key_label);
        foot.append(&hint2);

        let close = gtk4::Button::with_label("\u{2715}  Close");
        close.add_css_class("ghost");
        close.set_tooltip_text(Some("Esc"));
        close.connect_clicked({
            let ctx = ctx.clone();
            move |_| ctx.act(Action::Close)
        });
        foot.append(&close);
        col.append(&foot);

        ChooserPage {
            root: col,
            first: new_row.clone(),
            heading,
            detail,
            new_key: new_chip,
            lib_key: lib_chip,
            close_key: close_key_label,
            signature: RefCell::new(String::new()),
        }
    }

    /// D23: a view change lands the keyboard somewhere usable, and the chooser
    /// is no exception — otherwise Tab starts from wherever focus was left.
    fn focus(&self) {
        self.first.grab_focus();
    }

    fn sync(&self, ctx: &Rc<Ctx>) {
        let (signature, dir, new_key, lib_key, close_key, detail) = {
            let a = ctx.state();
            let dir = a.config.default_direction;
            let new_key = ui::pretty_key(&a.config.binding(Command::NewNote));
            let lib_key = ui::pretty_key(&a.config.binding(Command::OpenLibrary));
            let close_key = ui::pretty_key(&a.config.binding(Command::Invoke));
            let detail = chooser_detail(&a);
            let signature =
                format!("{dir:?}|{new_key}|{lib_key}|{close_key}|{detail}");
            (signature, dir, new_key, lib_key, close_key, detail)
        };
        if *self.signature.borrow() == signature {
            return;
        }
        *self.signature.borrow_mut() = signature;

        set_direction(&self.heading, dir);
        set_text(&self.new_key, &new_key);
        set_text(&self.lib_key, &lib_key);
        set_text(&self.close_key, &close_key);
        set_text(&self.detail, &detail);
    }
}

/// The one line under "My notes": what is actually in the library.
fn chooser_detail(a: &App) -> String {
    if a.order.is_empty() {
        return "Nothing here yet \u{2014} start with a new note".to_string();
    }
    format!(
        "{} note{} \u{00b7} {} Hebrew \u{00b7} search, reopen, delete",
        a.order.len(),
        if a.order.len() == 1 { "" } else { "s" },
        a.hebrew_count()
    )
}

/// One full-width destination row. Returns the row, the label holding its key
/// and the label holding its detail line, which the page keeps so a rebinding
/// or a library change updates them in place.
fn choice_row(
    ctx: &Rc<Ctx>,
    icon: &str,
    title: &str,
    detail: &str,
    action: Action,
) -> (gtk4::Button, gtk4::Label, gtk4::Label) {
    let row = gtk4::Button::new();
    row.add_css_class("choice-row");

    let outer = gtk4::Box::new(gtk4::Orientation::Horizontal, 16);
    let icon_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    icon_box.add_css_class("choice-icon");
    icon_box.set_valign(gtk4::Align::Center);
    let glyph = gtk4::Label::new(Some(icon));
    glyph.add_css_class("choice-glyph");
    icon_box.append(&glyph);
    outer.append(&icon_box);

    let texts = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    let t = gtk4::Label::new(Some(title));
    t.add_css_class("choice-title");
    t.set_xalign(0.0);
    texts.append(&t);
    let d = gtk4::Label::new(Some(detail));
    d.add_css_class("choice-count");
    d.set_xalign(0.0);
    d.set_wrap(true);
    texts.append(&d);
    outer.append(&texts);

    let chip = keycap("");
    chip.set_valign(gtk4::Align::Center);
    outer.append(&chip);
    let detail_label = d.clone();

    let arrow = gtk4::Label::new(Some("\u{2192}"));
    arrow.add_css_class("choice-arrow");
    arrow.set_valign(gtk4::Align::Center);
    outer.append(&arrow);

    row.set_child(Some(&outer));
    row.connect_clicked({
        let ctx = ctx.clone();
        move |_| ctx.act(action.clone())
    });
    (row, chip, detail_label)
}

// ---- editor ----------------------------------------------------------------

/// Capture. The default surface and deliberately almost empty: the text, one
/// quiet line of status, and nothing that asks for a decision.
struct EditorPage {
    root: gtk4::Box,
    chrome: Chrome,
    name: gtk4::Entry,
    view: gtk4::TextView,
    /// What the buffer holds, as far as the UI knows. The buffer is written
    /// only when the app's text differs from this, so a keystroke never
    /// round-trips through the state.
    buffer_text: Rc<RefCell<String>>,
    count: gtk4::Label,
    notes: KeyButton,
    dir: KeyButton,
    export: KeyButton,
    delete: KeyButton,
    save: KeyButton,
    last_dir: Cell<Option<Direction>>,
    last_has_id: Cell<Option<bool>>,
    last_keys: RefCell<String>,
}

impl EditorPage {
    fn build(ctx: &Rc<Ctx>) -> EditorPage {
        let col = page();
        col.set_spacing(6);

        let chrome = Chrome::build(ctx, "batnotes", true);
        col.append(&chrome.root);
        col.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

        // The note's name: the file on disk. It previews what the title would
        // produce while that is still true, and stops following the title the
        // moment it is edited by hand (D2). This field is the only rename
        // affordance there is (D12).
        let name_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let name_caption = gtk4::Label::new(Some("NAME"));
        name_caption.add_css_class("overline");
        name_caption.set_valign(gtk4::Align::Center);
        name_row.append(&name_caption);
        let name = gtk4::Entry::new();
        name.add_css_class("name-field");
        name.set_placeholder_text(Some("untitled"));
        name.set_hexpand(true);
        name.set_tooltip_text(Some("The file this note is saved as"));
        name.connect_changed({
            let ctx = ctx.clone();
            move |e| {
                if ctx.is_quiet() {
                    return;
                }
                let text = e.text().to_string();
                let a = ctx.state();
                if a.ed_name_detached && a.ed_name == text {
                    return;
                }
                drop(a);
                ctx.act(Action::SetName(text));
            }
        });
        name_row.append(&name);
        let name_ext = gtk4::Label::new(Some(".txt"));
        name_ext.add_css_class("subtitle");
        name_ext.set_valign(gtk4::Align::Center);
        name_row.append(&name_ext);
        col.append(&name_row);

        let count = gtk4::Label::new(None);
        count.add_css_class("subtitle");
        count.set_xalign(0.0);

        let view = gtk4::TextView::new();
        view.set_wrap_mode(gtk4::WrapMode::WordChar);
        view.set_hexpand(true);
        view.set_vexpand(true);
        view.add_css_class("note");
        view.add_css_class("writing");
        view.set_top_margin(14);
        view.set_bottom_margin(14);
        view.set_left_margin(16);
        view.set_right_margin(16);

        let buffer_text = Rc::new(RefCell::new(String::new()));
        view.buffer().connect_changed({
            let ctx = ctx.clone();
            let buffer_text = buffer_text.clone();
            let count = count.clone();
            move |b| {
                // A signal fired by our own `set_text` is not an edit.
                if ctx.is_quiet() {
                    return;
                }
                let text = b.text(&b.start_iter(), &b.end_iter(), false).to_string();
                *buffer_text.borrow_mut() = text.clone();
                set_text(&count, &count_text(&text));
                // try_borrow: the UI may be inside a read of the state when
                // this fires, and a panic here would abort the process.
                let Ok(mut app) = ctx.app.try_borrow_mut() else {
                    return;
                };
                if app.ed_text == text {
                    return;
                }
                app.ed_text = text;
                app.note_edited();
            }
        });
        col.append(&view);

        let foot = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        count.set_hexpand(true);
        foot.append(&count);

        // Every action is reachable by button as well as by key.
        let notes = KeyButton::build(ctx, "\u{25a6}  My notes", Command::OpenLibrary, "ghost");
        notes.on_click(ctx, |c| c.act(Action::OpenLibrary));
        foot.append(&notes.button);

        // Direction was only ever reachable through a keyboard shortcut that
        // nothing on screen mentioned. SRS F7 asks for it to be selectable,
        // and for a Hebrew note the difference is the whole layout.
        let dir = KeyButton::build(ctx, "\u{202b} RTL", Command::ToggleDirection, "ghost");
        dir.button
            .set_tooltip_text(Some("Switch the base writing direction"));
        dir.on_click(ctx, |c| {
            let next = c.state().ed_dir.other();
            c.act(Action::SetDirection(next));
        });
        foot.append(&dir.button);

        // Delete is here as well as on the row, so a note can be removed from
        // where it is being read.
        // Every button in this footer carries its key; export was the one
        // action in the editor that needed a mouse (D23).
        let export = KeyButton::build(ctx, "Export", Command::Export, "ghost");
        export
            .button
            .set_tooltip_text(Some("Write a copy to your downloads folder"));
        export.on_click(ctx, |c| {
            // Bind the id before acting: a `Ref` held across the `if let` body
            // would still be borrowed when `act` asks for it mutably.
            let id = c.state().ed_id.clone();
            if let Some(id) = id {
                c.act(Action::ExportNote(id));
            }
        });
        foot.append(&export.button);

        let delete = KeyButton::build(ctx, "Delete", Command::DeleteNote, "ghost");
        delete.on_click(ctx, |c| {
            let id = c.state().ed_id.clone();
            if let Some(id) = id {
                c.act(Action::ConfirmDelete(id));
            }
        });
        foot.append(&delete.button);

        let save = KeyButton::build(ctx, "Save", Command::SaveClose, "primary");
        save.on_click(ctx, |c| c.act(Action::Save { close: true }));
        foot.append(&save.button);
        col.append(&foot);

        EditorPage {
            root: col,
            chrome,
            name,
            view,
            buffer_text,
            count,
            notes,
            dir,
            export,
            delete,
            save,
            last_dir: Cell::new(None),
            last_has_id: Cell::new(None),
            last_keys: RefCell::new(String::new()),
        }
    }

    /// Put the caret in the note. Called when the editor becomes the visible
    /// view, not on every tick — that would take the caret back from the user.
    fn focus(&self) {
        self.view.grab_focus();
    }

    /// Put the caret in the name field (D12: `Ctrl+R`).
    fn focus_name(&self) {
        self.name.grab_focus();
        self.name.select_region(0, -1);
    }

    fn sync(&self, ctx: &Rc<Ctx>) {
        let (name_shown, dir, has_id, same_text, key_sig) = {
            let a = ctx.state();
            // An untouched empty draft shows the placeholder rather than the
            // name it would get, which is what makes the field read as a field.
            let name_shown = if !a.ed_name_detached && a.ed_text.trim().is_empty() {
                String::new()
            } else {
                a.effective_name()
            };
            let same = self.buffer_text.borrow().as_str() == a.ed_text.as_str();
            // The buttons carry the key for their own action, so a rebinding
            // has to reach them.
            let key_sig = format!(
                "{}|{}|{}|{}|{}|{}|{}|{}",
                a.config.binding(Command::OpenLibrary),
                a.config.binding(Command::ToggleDirection),
                a.config.binding(Command::DeleteNote),
                a.config.binding(Command::SaveClose),
                a.config.binding(Command::Export),
                a.config.binding(Command::Back),
                a.config.binding(Command::Settings),
                a.config.binding(Command::Rename),
            );
            (name_shown, a.ed_dir, a.ed_id.is_some(), same, key_sig)
        };

        // While the caret is in the name field the user is typing a name, not
        // reading a preview: leave the text alone until they leave the field,
        // which is also when a name they typed is shown back to them slugged.
        if !self.name.has_focus() && self.name.text().as_str() != name_shown {
            let _quiet = ctx.quiet();
            self.name.set_text(&name_shown);
        }

        if self.last_dir.get() != Some(dir) {
            self.last_dir.set(Some(dir));
            set_direction(&self.view, dir);
            self.dir.set_text(if dir == Direction::Rtl {
                "\u{202b} RTL"
            } else {
                "\u{202a} LTR"
            });
        }

        if self.last_has_id.get() != Some(has_id) {
            self.last_has_id.set(Some(has_id));
            self.export.set_visible(has_id);
            self.delete.set_visible(has_id);
        }

        if !self.last_keys.borrow().eq(&key_sig) {
            *self.last_keys.borrow_mut() = key_sig;
            let a = ctx.state();
            self.chrome.sync(&a.config);
            self.notes.sync(&a.config);
            self.dir.sync(&a.config);
            self.export.sync(&a.config);
            self.delete.sync(&a.config);
            self.save.sync(&a.config);
        }

        // The app changed the text under us: a note was opened, discarded or
        // cleared. Write it into the buffer once, and let the caret stay
        // wherever the user last put it.
        if !same_text {
            let text = ctx.state().ed_text.clone();
            *self.buffer_text.borrow_mut() = text.clone();
            let _quiet = ctx.quiet();
            self.view.buffer().set_text(&text);
            set_text(&self.count, &count_text(&text));
        }
    }
}

/// The status line under the note: how much is there, in the units a person
/// checks while writing.
fn count_text(text: &str) -> String {
    format!(
        "{} chars \u{00b7} {} words \u{00b7} {} lines",
        text.chars().count(),
        text.split_whitespace().count(),
        text.lines().count()
    )
}

// ---- library ---------------------------------------------------------------

/// One line of the list, pre-rendered from the index. Built only when the
/// contents change, so moving the selection does not re-read every note.
#[derive(PartialEq)]
struct RowModel {
    id: String,
    /// The file's name: what the note is called on disk.
    name: String,
    title: String,
    preview: String,
    meta: String,
    rtl: bool,
}

struct LibraryPage {
    root: gtk4::Box,
    chrome: Chrome,
    count: gtk4::Label,
    add: KeyButton,
    search: gtk4::SearchEntry,
    list: gtk4::ListBox,
    scroller: gtk4::ScrolledWindow,
    empty: gtk4::Box,
    empty_title: gtk4::Label,
    empty_detail: gtk4::Label,
    up: KeyButton,
    down: KeyButton,
    delete: KeyButton,

    /// Fingerprint of what the rows were built from. Reading every note's
    /// preview on each tick would make an idle overlay cost real work.
    rows_key: Cell<u64>,
    last_query: RefCell<String>,
    last_selected: Cell<usize>,
    last_keys: RefCell<String>,
    last_empty: Cell<Option<bool>>,
}

impl LibraryPage {
    fn build(ctx: &Rc<Ctx>) -> LibraryPage {
        let col = page();
        col.set_spacing(8);

        let chrome = Chrome::build(ctx, "batnotes", true);
        col.append(&chrome.root);

        let h = gtk4::Label::new(Some("My notes"));
        h.add_css_class("display");
        h.set_xalign(0.0);
        col.append(&h);

        let count = gtk4::Label::new(None);
        count.add_css_class("lede");
        count.set_xalign(0.0);

        // Adding from the list: the review flow is also a place you notice you
        // need another note. One button is enough.
        let head_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        let add = KeyButton::build(ctx, "+  New note", Command::NewNote, "primary");
        add.on_click(ctx, |c| c.act(Action::NewNote));
        head_row.append(&add.button);
        head_row.append(&count);
        col.append(&head_row);

        // Kept across redraws: rebuilding it on each keystroke destroyed the
        // entry the user was typing into.
        let search = gtk4::SearchEntry::new();
        search.set_placeholder_text(Some("Search titles and content\u{2026}"));
        search.add_css_class("search");
        search.connect_search_changed({
            let ctx = ctx.clone();
            move |ent| {
                if ctx.is_quiet() {
                    return;
                }
                let text = ent.text().to_string();
                if ctx.state().query == text {
                    return;
                }
                ctx.act(Action::SetQuery(text));
            }
        });
        col.append(&search);

        let list = gtk4::ListBox::new();
        list.set_selection_mode(gtk4::SelectionMode::Single);
        list.set_vexpand(true);
        list.add_css_class("library");
        // Without this a single click selects a row and nothing happens: there
        // was no activation handler at all, so the list was a picture of your
        // notes rather than a way into them.
        list.set_activate_on_single_click(true);
        list.connect_row_activated({
            let ctx = ctx.clone();
            move |_, row| {
                if std::env::var_os("BATNOTES_DEBUG_UI").is_some() {
                    eprintln!("batnotes: row activated {}", row.index());
                }
                let i = row.index() as usize;
                // Bound first: the `Ref` a scrutinee holds lives through an
                // `if let` body, and `act` needs the cell mutably.
                let id = ctx.state().rows.get(i).map(|r| r.id.clone());
                if let Some(id) = id {
                    ctx.act(Action::OpenNote(id));
                }
            }
        });
        list.connect_selected_rows_changed({
            let ctx = ctx.clone();
            move |list| {
                if ctx.is_quiet() {
                    return;
                }
                if let Some(row) = list.selected_row() {
                    let i = row.index() as usize;
                    if ctx.state().selected != i {
                        ctx.act(Action::Select(i));
                    }
                }
            }
        });

        let scroller = gtk4::ScrolledWindow::builder()
            .child(&list)
            .vexpand(true)
            .hexpand(true)
            .build();
        scroller.add_css_class("note-surface");
        col.append(&scroller);

        // The empty state and the list take turns; both exist from the start
        // so switching between them does not rebuild the page.
        let empty = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        empty.add_css_class("empty-state");
        empty.set_valign(gtk4::Align::Center);
        empty.set_vexpand(true);
        let empty_title = gtk4::Label::new(None);
        empty_title.add_css_class("empty-title");
        empty_title.set_xalign(0.5);
        empty_title.set_hexpand(true);
        empty.append(&empty_title);
        let empty_detail = gtk4::Label::new(None);
        empty_detail.add_css_class("subtitle");
        empty_detail.set_wrap(true);
        empty_detail.set_justify(gtk4::Justification::Center);
        empty_detail.set_xalign(0.5);
        empty_detail.set_hexpand(true);
        empty.append(&empty_detail);
        empty.set_visible(false);
        col.append(&empty);

        let footer = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let up = KeyButton::build(ctx, "\u{2191}", Command::MoveUp, "ghost");
        up.button
            .set_tooltip_text(Some("Move the selected note up"));
        up.on_click(ctx, |c| c.act(Action::MoveSelected(-1)));
        footer.append(&up.button);
        let down = KeyButton::build(ctx, "\u{2193}", Command::MoveDown, "ghost");
        down.button
            .set_tooltip_text(Some("Move the selected note down"));
        down.on_click(ctx, |c| c.act(Action::MoveSelected(1)));
        footer.append(&down.button);

        let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        footer.append(&spacer);

        let delete = KeyButton::build(ctx, "Delete", Command::DeleteNote, "ghost");
        delete.on_click(ctx, |c| c.act(Action::DeleteFocused));
        footer.append(&delete.button);
        col.append(&footer);

        LibraryPage {
            root: col,
            chrome,
            count,
            add,
            search,
            list,
            scroller,
            empty,
            empty_title,
            empty_detail,
            up,
            down,
            delete,
            rows_key: Cell::new(0),
            last_query: RefCell::new(String::new()),
            last_selected: Cell::new(usize::MAX),
            last_keys: RefCell::new(String::new()),
            last_empty: Cell::new(None),
        }
    }

    fn focus_search(&self) {
        self.search.grab_focus();
    }

    /// Put the keyboard on the list, so the arrows, Enter and Delete the hint
    /// bar advertises actually reach it. Without this the list opened with
    /// nothing focused and every one of those keys did nothing.
    fn focus_list(&self) {
        self.list.grab_focus();
    }

    fn sync(&self, ctx: &Rc<Ctx>) {
        // Two phases on purpose. The fingerprint is cheap; turning notes into
        // rows reads every body in the list, and doing that twenty times a
        // second would make an idle overlay cost real work.
        let (count_line, query, selected, key, key_sig) = {
            let a = ctx.state();
            let count_line = format!(
                "{} note{} on disk \u{00b7} search names, titles and contents",
                a.order.len(),
                if a.order.len() == 1 { "" } else { "s" }
            );
            let key_sig = format!(
                "{}|{}|{}|{}|{}|{}|{}",
                a.config.binding(Command::NewNote),
                a.config.binding(Command::MoveUp),
                a.config.binding(Command::MoveDown),
                a.config.binding(Command::DeleteNote),
                a.config.binding(Command::Back),
                a.config.binding(Command::Settings),
                a.config.binding(Command::FocusSearch),
            );
            (count_line, a.query.clone(), a.selected, library_key(&a), key_sig)
        };

        set_text(&self.count, &count_line);

        if *self.last_keys.borrow() != key_sig {
            *self.last_keys.borrow_mut() = key_sig;
            let a = ctx.state();
            self.chrome.sync(&a.config);
            self.add.sync(&a.config);
            self.up.sync(&a.config);
            self.down.sync(&a.config);
            self.delete.sync(&a.config);
        }

        if *self.last_query.borrow() != query {
            *self.last_query.borrow_mut() = query.clone();
            let _quiet = ctx.quiet();
            if self.search.text().as_str() != query {
                self.search.set_text(&query);
            }
        }

        if self.rows_key.get() != key {
            self.rows_key.set(key);
            let models = self.models(ctx);
            self.rebuild_rows(ctx, &models);
            self.sync_empty(&query, models.is_empty());
        }

        if self.last_selected.get() != selected {
            self.last_selected.set(selected);
            self.apply_selection(ctx, selected);
        }
    }

    /// Read the visible notes into rows. Called only when the fingerprint of
    /// the list has changed.
    fn models(&self, ctx: &Rc<Ctx>) -> Vec<RowModel> {
        let a = ctx.state();
        a.rows
            .iter()
            .filter_map(|row| {
                let doc = a.index.get(&row.id)?;
                let preview = match row.at {
                    Some(at) if !a.query.is_empty() => a.index.snippet(&row.id, at, 28, 42),
                    _ => a
                        .index
                        .preview_body(&row.id, a.config.preview_lines)
                        .replace('\n', "  "),
                };
                Some(RowModel {
                    id: row.id.clone(),
                    name: doc.name.as_str().to_string(),
                    title: doc.title.as_str().to_string(),
                    preview,
                    meta: format!(
                        "{folder} \u{00b7} {ago} \u{00b7} {chars} chars",
                        // D6: with several folders merged into one list, a row
                        // has to say which folder it came from.
                        folder = doc
                            .path
                            .parent()
                            .and_then(|p| p.file_name())
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        ago = pretty_ago(&doc.path),
                        chars = doc.content.chars().count(),
                    ),
                    rtl: doc.direction == Direction::Rtl,
                })
            })
            .collect()
    }

    /// The list and the empty state take turns. "Nothing here yet" used to sit
    /// underneath a full-height empty panel, so it read as a footnote to a
    /// blank area.
    fn sync_empty(&self, query: &str, is_empty: bool) {
        if self.last_empty.get() == Some(is_empty) {
            return;
        }
        self.last_empty.set(Some(is_empty));
        set_visible(&self.scroller, !is_empty);
        set_visible(&self.empty, is_empty);
        if is_empty {
            let (title, detail) = if query.is_empty() {
                ("No notes yet", "Press A, or use New note, to write the first one.")
            } else {
                (
                    "Nothing matches",
                    "Search covers names, titles and the whole body \u{2014} in Hebrew too.",
                )
            };
            set_text(&self.empty_title, title);
            set_text(&self.empty_detail, detail);
        }
    }

    fn rebuild_rows(&self, ctx: &Rc<Ctx>, models: &[RowModel]) {
        while let Some(c) = self.list.first_child() {
            self.list.remove(&c);
        }
        if std::env::var_os("BATNOTES_DEBUG_UI").is_some() {
            eprintln!("batnotes: rows rebuilt n={}", models.len());
        }
        for m in models {
            self.list.append(&note_row(ctx, m));
        }
        // A rebuilt list has no selection; force it back on.
        self.last_selected.set(usize::MAX);
    }

    fn apply_selection(&self, ctx: &Rc<Ctx>, selected: usize) {
        let _quiet = ctx.quiet();
        match self.list.row_at_index(selected as i32) {
            Some(row) => self.list.select_row(Some(&row)),
            None => self.list.unselect_all(),
        }
        // The row class, not GTK's own selection colour, is what the sheet
        // styles — the theme's blue would be the only foreign colour on screen.
        let mut i = 0;
        while let Some(row) = self.list.row_at_index(i) {
            set_class(&row, "selected", i as usize == selected);
            i += 1;
        }
    }
}

/// Fingerprint of everything the rows are built from.
///
/// Notes are files, and a save replaces the whole index, so the index pointer
/// stands in for "some note's content changed". The minute bucket lets the
/// "3m ago" lines age without re-reading anything else.
fn library_key(a: &App) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (std::sync::Arc::as_ptr(&a.index) as usize).hash(&mut h);
    a.query.hash(&mut h);
    a.config.preview_lines.hash(&mut h);
    a.rows.len().hash(&mut h);
    for r in &a.rows {
        r.id.hash(&mut h);
        r.at.hash(&mut h);
    }
    a.order.len().hash(&mut h);
    let minute = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 60)
        .unwrap_or(0);
    minute.hash(&mut h);
    h.finish()
}

/// One note in the list.
fn note_row(ctx: &Rc<Ctx>, model: &RowModel) -> gtk4::ListBoxRow {
    let r = gtk4::ListBoxRow::new();
    // The class the stylesheet already described. Nothing ever added it, so
    // rows rendered with no padding, no hover and no selection state.
    r.add_css_class("note-row");
    let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 2);

    // The note's own direction decides how its text is laid out. A Hebrew note
    // left-aligned and bidi-reordered against the left margin reads like a
    // bug; the list's own order, scrollbar and delete button stay put so the
    // list still reads as one list.
    let align = if model.rtl { 1.0 } else { 0.0 };
    let head = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let text_col = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    text_col.set_hexpand(true);
    set_direction(&text_col, if model.rtl { Direction::Rtl } else { Direction::Ltr });

    // Name over title: the file it lives in, then what it says (D2).
    let name = gtk4::Label::new(Some(&model.name));
    name.add_css_class("note-name");
    name.set_xalign(align);
    name.set_hexpand(true);
    name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    // Two folders can hold the same file name, so the row carries the path.
    name.set_tooltip_text(Some(&model.id));
    text_col.append(&name);

    let title = gtk4::Label::new(Some(&model.title));
    title.add_css_class("note-title");
    title.set_xalign(align);
    title.set_hexpand(true);
    title.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    text_col.append(&title);

    let p = gtk4::Label::new(Some(&model.preview));
    p.add_css_class("note-preview");
    p.set_xalign(align);
    p.set_wrap(true);
    p.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    p.set_max_width_chars(90);
    text_col.append(&p);

    let meta = gtk4::Label::new(Some(&model.meta));
    meta.add_css_class("subtitle");
    meta.set_xalign(align);
    text_col.append(&meta);

    head.append(&text_col);

    // Every row carries its own delete, rather than hiding it behind a hover
    // state that is easy to miss.
    let del = gtk4::Button::with_label("\u{2715}");
    del.add_css_class("flat");
    del.add_css_class("row-delete");
    del.set_tooltip_text(Some("Delete this note"));
    del.set_valign(gtk4::Align::Start);
    del.connect_clicked({
        let ctx = ctx.clone();
        let id = model.id.clone();
        move |_| ctx.act(Action::ConfirmDelete(id.clone()))
    });
    head.append(&del);
    inner.append(&head);

    r.set_child(Some(&inner));
    r
}

// ---- settings --------------------------------------------------------------

/// One rebindable command in the Keys tab.
struct KeyRow {
    row: gtk4::ListBoxRow,
    cap: gtk4::Label,
    cmd: Command,
}

impl KeyRow {
    fn build(ctx: &Rc<Ctx>, cmd: Command) -> KeyRow {
        let row = gtk4::ListBoxRow::new();
        row.add_css_class("keys-row");
        let inner = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);

        let label = gtk4::Label::new(Some(cmd.label()));
        label.set_xalign(0.0);
        // The command keeps its natural width and the description takes the
        // slack, so the keys stay in one column and the description is not
        // squeezed into two short lines.
        label.set_hexpand(false);
        label.set_wrap(true);
        label.set_valign(gtk4::Align::Center);
        inner.append(&label);

        let detail = gtk4::Label::new(Some(cmd.detail()));
        detail.add_css_class("subtitle");
        detail.set_xalign(0.0);
        detail.set_hexpand(true);
        detail.set_wrap(true);
        detail.set_valign(gtk4::Align::Center);
        inner.append(&detail);

        let cap = keycap("");
        inner.append(&cap);

        let rec = gtk4::Button::with_label("Record");
        rec.add_css_class("ghost");
        rec.set_valign(gtk4::Align::Center);
        rec.set_tooltip_text(Some("Press the new key combination"));
        rec.connect_clicked({
            let ctx = ctx.clone();
            move |_| {
                {
                    let mut a = ctx.app.borrow_mut();
                    a.recording = Some(cmd);
                }
                ctx.refresh();
            }
        });
        inner.append(&rec);

        row.set_child(Some(&inner));
        KeyRow { row, cap, cmd }
    }
}

struct SettingsPage {
    root: gtk4::Box,
    chrome: Chrome,
    tabs: Vec<gtk4::Button>,
    stack: gtk4::Stack,

    // General
    theme: Segmented,
    preview_value: gtk4::Label,
    preview_key: gtk4::Label,
    preview_minus: gtk4::Button,
    preview_plus: gtk4::Button,
    default_dir: Segmented,
    focus_loss: Segmented,
    fsync: gtk4::Switch,
    keep_above: gtk4::Switch,
    use_portal: gtk4::Switch,
    autostart: Option<gtk4::Switch>,

    // Keys
    key_rows: Vec<KeyRow>,
    restart_note: gtk4::Label,
    hotkey_state: gtk4::Label,
    hotkey_warn: gtk4::Label,
    hotkey_help: gtk4::Label,
    apply: gtk4::Button,

    // Storage
    roots_box: gtk4::Box,
    roots_key: RefCell<String>,
    storage_stats: gtk4::Label,

    last_keys: RefCell<String>,
}

impl SettingsPage {
    fn build(ctx: &Rc<Ctx>) -> SettingsPage {
        let root = page();
        root.set_spacing(4);

        let chrome = Chrome::build(ctx, "batnotes", true);
        root.append(&chrome.root);

        // One shape for the three tabs, so it is obvious they are three views
        // of the same screen.
        let tabs_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        tabs_box.add_css_class("tabbar");
        let mut tabs = Vec::new();
        for tab in ui::Tab::ALL {
            let b = gtk4::Button::with_label(tab.label());
            b.add_css_class("ghost");
            b.connect_clicked({
                let ctx = ctx.clone();
                move |_| ctx.act(Action::SelectTab(tab))
            });
            tabs_box.append(&b);
            tabs.push(b);
        }
        root.append(&tabs_box);
        root.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

        let stack = gtk4::Stack::new();
        stack.set_vexpand(true);
        stack.set_transition_type(gtk4::StackTransitionType::None);
        stack.set_hhomogeneous(false);
        stack.set_vhomogeneous(false);

        // --- General ---
        let general = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        general.add_css_class("settings");

        // The desktop being dark must not decide what this window looks like:
        // the app paints its own colours either way, so the choice is explicit.
        let theme = Segmented::build(ctx, &["Light", "Dark"], |i| {
            Action::SetTheme(if i == 1 { config::Theme::Dark } else { config::Theme::Light })
        });
        general.append(&setting_row(
            "Appearance",
            "Light or dark, independent of your desktop theme",
            theme.root.clone().upcast::<gtk4::Widget>(),
        ));

        // F20 asked for this and it was only reachable from the keyboard.
        let preview_value = gtk4::Label::new(Some("3"));
        preview_value.add_css_class("kbd");
        preview_value.set_valign(gtk4::Align::Center);
        let preview_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let preview_minus = gtk4::Button::with_label("\u{2212}");
        preview_minus.add_css_class("ghost");
        preview_minus.connect_clicked({
            let ctx = ctx.clone();
            move |_| {
                let n = ctx.state().config.preview_lines.saturating_sub(1).max(1);
                ctx.act(Action::SetPreviewLines(n));
            }
        });
        preview_box.append(&preview_minus);
        preview_box.append(&preview_value);
        let preview_plus = gtk4::Button::with_label("+");
        preview_plus.add_css_class("ghost");
        preview_plus.connect_clicked({
            let ctx = ctx.clone();
            move |_| {
                let n = (ctx.state().config.preview_lines + 1).min(8);
                ctx.act(Action::SetPreviewLines(n));
            }
        });
        preview_box.append(&preview_plus);
        // The keyboard shortcut for this setting has no button of its own, so
        // the row carries its key.
        let preview_controls = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        preview_controls.append(&preview_box);
        let preview_key = keycap("");
        preview_key.set_tooltip_text(Some("More / fewer preview lines"));
        preview_controls.append(&preview_key);
        general.append(&setting_row(
            "Preview lines",
            "How much of each note the list shows",
            preview_controls.upcast::<gtk4::Widget>(),
        ));

        let default_dir = Segmented::build(ctx, &["LTR", "RTL"], |i| {
            Action::SetDefaultDirection(if i == 1 { Direction::Rtl } else { Direction::Ltr })
        });
        general.append(&setting_row(
            "Default direction",
            "Starting direction for new notes",
            default_dir.root.clone().upcast::<gtk4::Widget>(),
        ));

        let focus_loss = Segmented::build(
            ctx,
            &[FocusLoss::AutoHide.label(), FocusLoss::Prompt.label(), FocusLoss::Never.label()],
            |i| Action::SetFocusLoss([FocusLoss::AutoHide, FocusLoss::Prompt, FocusLoss::Never][i]),
        );
        general.append(&setting_row(
            "When focus is lost",
            "Unsaved writing is never discarded silently",
            focus_loss.root.clone().upcast::<gtk4::Widget>(),
        ));

        let fsync = switch(ctx, Action::SetFsync);
        general.append(&setting_row(
            "fsync before atomic rename",
            "Slower saves, no data loss on power cut",
            fsync.clone().upcast::<gtk4::Widget>(),
        ));

        let keep_above = switch(ctx, Action::SetKeepAbove);
        general.append(&setting_row(
            "Keep the overlay above other windows",
            "So typing underneath does not bury what you are writing",
            keep_above.clone().upcast::<gtk4::Widget>(),
        ));

        let use_portal = switch(ctx, Action::SetUsePortal);
        general.append(&setting_row(
            "Use the XDG GlobalShortcuts portal",
            "Off by default \u{2014} it crashes the portal daemon on some desktops",
            use_portal.clone().upcast::<gtk4::Widget>(),
        ));

        // D17: starting at login is its own switch. It used to be a hidden side
        // effect of the shortcut button, with no way to see or reverse it.
        let autostart = crate::platform::autostart_supported().then(|| {
            let s = switch(ctx, Action::SetAutostart);
            general.append(&setting_row(
                "Start at login",
                "Runs in the background so the global key works after a reboot",
                s.clone().upcast::<gtk4::Widget>(),
            ));
            s
        });

        // --- Keys ---
        let keys = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        let list = gtk4::ListBox::new();
        list.add_css_class("keys");
        let mut key_rows = Vec::new();
        for cmd in config::ALL_COMMANDS.iter().copied() {
            let row = KeyRow::build(ctx, cmd);
            list.append(&row.row);
            key_rows.push(row);
        }
        let key_scroller = gtk4::ScrolledWindow::builder()
            .child(&list)
            .vexpand(true)
            .hexpand(true)
            .build();
        key_scroller.add_css_class("note-surface");
        keys.append(&key_scroller);

        let reset = gtk4::Button::with_label("Reset all bindings");
        reset.add_css_class("ghost");
        reset.connect_clicked({
            let ctx = ctx.clone();
            move |_| ctx.act(Action::ResetBindings)
        });
        keys.append(&reset);

        // The global trigger is registered once, at startup. If what is
        // configured no longer matches what the compositor is holding, say so:
        // otherwise every button in the app advertises a shortcut that does
        // nothing yet.
        let restart_note = gtk4::Label::new(Some(
            "The global keys changed, but the compositor still holds the old ones. \
             They take effect the next time batnotes starts.",
        ));
        restart_note.add_css_class("warn");
        restart_note.set_wrap(true);
        restart_note.set_xalign(0.0);
        restart_note.set_visible(false);
        keys.append(&restart_note);

        let hotkey_warn = gtk4::Label::new(Some(
            "The global key is not active yet. Until it is, open batnotes from your app launcher.",
        ));
        hotkey_warn.add_css_class("notice-text");
        hotkey_warn.set_wrap(true);
        hotkey_warn.set_xalign(0.0);
        hotkey_warn.set_visible(false);
        keys.append(&hotkey_warn);

        let hotkey_state = gtk4::Label::new(None);
        hotkey_state.add_css_class("ok");
        hotkey_state.set_wrap(true);
        hotkey_state.set_xalign(0.0);
        keys.append(&hotkey_state);

        // D15: which mechanism is live, and which one would work here. The
        // three ways a global key can exist are not interchangeable, and
        // guessing which one applies is the whole difficulty of this feature.
        let hotkey_help = gtk4::Label::new(None);
        hotkey_help.add_css_class("subtitle");
        hotkey_help.set_wrap(true);
        hotkey_help.set_xalign(0.0);
        keys.append(&hotkey_help);

        // D14: only offered where it can actually work.
        let apply = gtk4::Button::with_label("Apply desktop shortcut");
        apply.add_css_class("primary");
        apply.set_halign(gtk4::Align::Start);
        apply.set_visible(false);
        apply.connect_clicked({
            let ctx = ctx.clone();
            move |_| ctx.act(Action::ApplyHotkey)
        });
        keys.append(&apply);

        // --- Storage ---
        let storage = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        let note = gtk4::Label::new(Some(
            "Every folder below is one library. Removing a folder forgets it \u{2014} no file is ever deleted.",
        ));
        note.add_css_class("subtitle");
        note.set_wrap(true);
        note.set_xalign(0.0);
        storage.append(&note);

        // D6: the folders, each with its own shown switch and Remove button.
        let roots_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        storage.append(&roots_box);

        let storage_stats = gtk4::Label::new(None);
        storage_stats.add_css_class("subtitle");
        storage_stats.set_xalign(0.0);
        storage.append(&storage_stats);

        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let add_folder = gtk4::Button::with_label("Add folder\u{2026}");
        add_folder.add_css_class("primary");
        add_folder.connect_clicked({
            let ctx = ctx.clone();
            move |_| {
                let dialog = gtk4::FileDialog::builder()
                    .title("Add a folder of notes")
                    .modal(true)
                    .build();
                let ctx = ctx.clone();
                let window = ctx.ui().map(|u| u.window.clone());
                dialog.select_folder(window.as_ref(), gio::Cancellable::NONE, move |result| {
                    if let Ok(file) = result {
                        if let Some(path) = file.path() {
                            ctx.act(Action::AddRoot(path));
                        }
                    }
                });
            }
        });
        row.append(&add_folder);
        let button = |text: &str, act: Action| {
            let b = gtk4::Button::with_label(text);
            b.add_css_class("ghost");
            b.connect_clicked({
                let ctx = ctx.clone();
                move |_| ctx.act(act.clone())
            });
            row.append(&b);
        };
        button("Import .txt", Action::ImportNotes);
        button("Rebuild index", Action::RebuildIndex);
        button("Open folder", Action::OpenNotesDir);
        storage.append(&row);

        let order_note = gtk4::Label::new(Some(
            "Each folder keeps its own .order.toml. The .txt files are the truth.",
        ));
        order_note.add_css_class("subtitle");
        order_note.set_wrap(true);
        order_note.set_xalign(0.0);
        storage.append(&order_note);

        for (name, child) in [
            ("general", general.upcast::<gtk4::Widget>()),
            ("keys", keys.upcast::<gtk4::Widget>()),
            ("storage", storage.upcast::<gtk4::Widget>()),
        ] {
            let scroller = gtk4::ScrolledWindow::builder()
                .child(&child)
                .vexpand(true)
                .hexpand(true)
                .build();
            scroller.add_css_class("note-surface");
            stack.add_named(&scroller, Some(name));
        }
        root.append(&stack);

        SettingsPage {
            root,
            chrome,
            tabs,
            stack,
            theme,
            preview_value,
            preview_key,
            preview_minus,
            preview_plus,
            default_dir,
            focus_loss,
            fsync,
            keep_above,
            use_portal,
            autostart,
            key_rows,
            restart_note,
            hotkey_state,
            hotkey_warn,
            hotkey_help,
            apply,
            roots_box,
            roots_key: RefCell::new(String::new()),
            storage_stats,
            last_keys: RefCell::new(String::new()),
        }
    }

    fn sync(&self, ctx: &Rc<Ctx>) {
        let key_sig = {
            let a = ctx.state();
            format!(
                "{}|{}|{}|{}",
                a.config.binding(Command::Back),
                a.config.binding(Command::Settings),
                a.config.binding(Command::Invoke),
                config::ALL_COMMANDS.len()
            )
        };
        if *self.last_keys.borrow() != key_sig {
            *self.last_keys.borrow_mut() = key_sig;
            self.chrome.sync(&ctx.state().config);
        }

        self.sync_tabs(ctx);
        self.sync_general(ctx);
        self.sync_keys(ctx);
        self.sync_storage(ctx);
    }

    /// Put the keyboard on the tab that is showing, so Tab walks the page that
    /// is actually on screen (D23).
    fn focus_tab(&self) {
        let i = self
            .stack
            .visible_child_name()
            .and_then(|name| match name.as_str() {
                "keys" => Some(1),
                "storage" => Some(2),
                _ => Some(0),
            })
            .unwrap_or(0);
        if let Some(b) = self.tabs.get(i) {
            b.grab_focus();
        }
    }

    fn sync_tabs(&self, ctx: &Rc<Ctx>) {
        let tab = ctx.state().settings_tab;
        for (i, b) in self.tabs.iter().enumerate() {
            let active = ui::Tab::ALL[i] == tab;
            set_class(b, "tab-active", active);
            set_class(b, "ghost", !active);
        }
        let name = match tab {
            ui::Tab::General => "general",
            ui::Tab::Keys => "keys",
            ui::Tab::Storage => "storage",
        };
        if self.stack.visible_child_name().as_deref() != Some(name) {
            self.stack.set_visible_child_name(name);
        }
    }

    fn sync_general(&self, ctx: &Rc<Ctx>) {
        let (theme, lines, dir, focus, fsync, keep, portal, autostart, preview_key) = {
            let a = ctx.state();
            (
                a.config.theme,
                a.config.preview_lines,
                a.config.default_direction,
                a.config.focus_loss,
                a.config.fsync,
                a.config.keep_above,
                a.config.use_portal,
                a.autostart,
                ui::pretty_key(&a.config.binding(Command::TogglePreviewLines)),
            )
        };
        // Writing widget state emits the very signals these switches listen
        // for; the quiet scope marks the write as ours.
        let _quiet = ctx.quiet();
        self.theme.set(if theme == config::Theme::Dark { 1 } else { 0 });
        set_text(&self.preview_value, &lines.to_string());
        self.preview_minus.set_sensitive(lines > 1);
        self.preview_plus.set_sensitive(lines < 8);
        self.default_dir
            .set(if dir == Direction::Rtl { 1 } else { 0 });
        self.focus_loss.set(
            [FocusLoss::AutoHide, FocusLoss::Prompt, FocusLoss::Never]
                .iter()
                .position(|f| *f == focus)
                .unwrap_or(0),
        );
        set_switch(&self.fsync, fsync);
        set_switch(&self.keep_above, keep);
        set_switch(&self.use_portal, portal);
        set_text(&self.preview_key, &preview_key);
        if let Some(sw) = &self.autostart {
            set_switch(sw, autostart);
        }
    }

    fn sync_keys(&self, ctx: &Rc<Ctx>) {
        let (recording, conflicts, restart, ok, backend, detail) = {
            let a = ctx.state();
            (
                a.recording,
                a.conflicts.clone(),
                a.trigger_restart_pending,
                a.hotkey.status.trigger_confirmed,
                a.hotkey.status.backend.label(),
                a.hotkey.status.detail.clone(),
            )
        };

        {
            let a = ctx.state();
            for kr in &self.key_rows {
                let is_recording = recording == Some(kr.cmd);
                let text = if is_recording {
                    "press keys\u{2026}".to_string()
                } else {
                    ui::pretty_key(&a.config.binding(kr.cmd))
                };
                set_text(&kr.cap, &text);
                let conflict = conflicts.contains(&kr.cmd);
                set_class(&kr.cap, "conflict", conflict);
                set_class(&kr.row, "conflict", conflict);
            }
        }

        set_visible(&self.restart_note, restart);
        set_visible(&self.hotkey_warn, !ok);
        // D14: the button is only offered on a desktop that reads what it
        // writes. Everywhere else the help line says what to do instead.
        let mechanism = crate::hotkey::desktop_shortcuts();
        self.apply.set_label(match mechanism {
            crate::hotkey::DesktopShortcuts::Gnome => "Add as a GNOME shortcut",
            _ => "Apply desktop shortcut",
        });
        set_visible(&self.apply, !ok && mechanism.can_write());
        set_text(
            &self.hotkey_help,
            match mechanism {
                crate::hotkey::DesktopShortcuts::Kde => {
                    "This desktop takes its global shortcuts from kglobalshortcutsrc, which is what the button above writes."
                }
                crate::hotkey::DesktopShortcuts::Gnome => {
                    "This desktop takes its global shortcuts from Settings \u{2192} Keyboard \u{2192} Custom Shortcuts, which the button above writes through gsettings."
                }
                crate::hotkey::DesktopShortcuts::None => {
                    "This desktop does not take a shortcut from an app. Bind `batnotes --show` in your own keyboard settings \u{2014} it signals the running copy over a socket and exits."
                }
            },
        );
        set_text(&self.hotkey_state, &format!("{backend} \u{2014} {detail}"));
        set_class(&self.hotkey_state, "ok", ok);
        set_class(&self.hotkey_state, "warn", !ok);
    }

    fn sync_storage(&self, ctx: &Rc<Ctx>) {
        let (roots, count, bytes) = {
            let a = ctx.state();
            (a.config.roots.clone(), a.order.len(), a.total_bytes)
        };

        let key = roots
            .iter()
            .map(|r| format!("{}={}", r.path.display(), r.shown))
            .collect::<Vec<_>>()
            .join("|");
        if *self.roots_key.borrow() != key {
            *self.roots_key.borrow_mut() = key;
            while let Some(c) = self.roots_box.first_child() {
                self.roots_box.remove(&c);
            }
            for root in &roots {
                self.roots_box.append(&root_row(ctx, root));
            }
        }

        set_text(
            &self.storage_stats,
            &format!(
                "{count} note{} visible \u{00b7} {:.1} KB on disk",
                if count == 1 { "" } else { "s" },
                bytes as f64 / 1024.0
            ),
        );
    }
}

/// A labelled on/off control. `set_active` from sync would otherwise be read
/// as the user flipping the switch.
fn switch(ctx: &Rc<Ctx>, action: impl Fn(bool) -> Action + 'static) -> gtk4::Switch {
    let s = gtk4::Switch::new();
    s.set_valign(gtk4::Align::Center);
    s.connect_state_set({
        let ctx = ctx.clone();
        move |_, v| {
            if ctx.is_quiet() {
                return glib::Propagation::Stop;
            }
            ctx.act(action(v));
            glib::Propagation::Proceed
        }
    });
    s
}

fn set_switch(s: &gtk4::Switch, v: bool) {
    if s.is_active() != v {
        s.set_active(v);
    }
}

/// One folder in Settings -> Storage: show it or hide it, and forget it.
fn root_row(ctx: &Rc<Ctx>, root: &crate::config::Root) -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    row.add_css_class("keys-row");

    let shown = gtk4::Switch::new();
    shown.set_active(root.shown);
    shown.set_valign(gtk4::Align::Center);
    shown.set_tooltip_text(Some("Show this folder in the library"));
    shown.connect_state_set({
        let ctx = ctx.clone();
        let path = root.path.clone();
        move |_, _| {
            if ctx.is_quiet() {
                return glib::Propagation::Stop;
            }
            // Applying the action rebuilds this list, which would destroy the
            // switch whose signal is being handled. Let the handler return
            // first and do the work on the next idle turn.
            let ctx = ctx.clone();
            let path = path.clone();
            glib::idle_add_local_once(move || ctx.act(Action::ToggleRoot(path)));
            glib::Propagation::Stop
        }
    });
    row.append(&shown);

    let label = gtk4::Label::new(Some(&root.path.display().to_string()));
    label.add_css_class("mono");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    row.append(&label);

    let remove = gtk4::Button::with_label("Remove");
    remove.add_css_class("ghost");
    remove.set_valign(gtk4::Align::Center);
    remove.set_tooltip_text(Some("Forget this folder. Its notes are not touched."));
    remove.connect_clicked({
        let ctx = ctx.clone();
        let path = root.path.clone();
        move |_| ctx.act(Action::RemoveRoot(path.clone()))
    });
    row.append(&remove);

    row
}

/// A settings line: what it does on the left, the control on the right.
fn setting_row(title: &str, sub: &str, control: gtk4::Widget) -> gtk4::Box {
    let b = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    // Without this the rows ran together into a wall of text and the controls
    // on the right were pushed off the edge of the window.
    b.add_css_class("setting-row");
    let text = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    let t = gtk4::Label::new(Some(title));
    t.add_css_class("choice-title");
    t.set_xalign(0.0);
    t.set_hexpand(true);
    t.set_wrap(true);
    text.append(&t);
    let s = gtk4::Label::new(Some(sub));
    s.add_css_class("subtitle");
    s.set_xalign(0.0);
    s.set_hexpand(true);
    s.set_wrap(true);
    text.append(&s);
    text.set_hexpand(true);
    b.append(&text);
    b.append(&control);
    b
}

// ---- input -----------------------------------------------------------------

impl Ui {
    fn wire_keys(self: &Rc<Self>) {
        let controller = gtk4::EventControllerKey::new();
        // Capture phase is required: in the bubble phase GtkTextView consumes
        // Ctrl+S as text handling, so Save never ran while the editor had
        // focus.
        controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
        self.window.add_controller(controller.clone());

        controller.connect_key_pressed({
            let ctx = self.ctx.clone();
            move |_, key, keycode, state| -> glib::Propagation {
                keylog(&format!("raw key={key:?} code={keycode} state={state:?}"));

                // Recording a new binding takes priority over everything.
                let recording = ctx.app.try_borrow().ok().and_then(|a| a.recording);
                if let Some(cmd) = recording {
                    if key == gdk::Key::Escape {
                        if let Ok(mut a) = ctx.app.try_borrow_mut() {
                            a.recording = None;
                        }
                        ctx.refresh();
                        return glib::Propagation::Stop;
                    }
                    if let Some(combo) = ui::combo_from(&key, keycode, &state) {
                        ctx.act(Action::SetBinding(cmd, combo));
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }

                // Hardware keycode, not the keysym: with a Hebrew layout GTK
                // reports Ctrl+S as `hebrew_dalet`, so shortcuts taken from
                // the keysym stop matching the moment you switch layouts.
                let combo = match ui::combo_from(&key, keycode, &state) {
                    Some(c) => c,
                    None => return glib::Propagation::Proceed,
                };
                let Some(ui) = ctx.ui() else {
                    return glib::Propagation::Proceed;
                };
                // A bare key means a letter the user is typing whenever a text
                // field has focus. Firing it there turned every "a" in a note
                // into New Note.
                let typing = ui.typing();
                let action = {
                    let a = ctx.state();
                    action_for(&a, &combo, typing)
                };
                keylog(&format!("  combo={combo:?} action={action:?}"));
                if let Some(action) = action {
                    ctx.act(action);
                }
                glib::Propagation::Proceed
            }
        });
    }

    fn wire_focus(self: &Rc<Self>) {
        let focus = gtk4::EventControllerFocus::new();
        self.window.add_controller(focus.clone());
        focus.connect_leave({
            let ctx = self.ctx.clone();
            move |_| {
                let ctx2 = ctx.clone();
                // Give the click that caused the blur time to land, otherwise
                // clicking a control closes the overlay before it is pressed.
                glib::timeout_add_local_once(Duration::from_millis(60), move || {
                    let Some(ui) = ctx2.ui() else { return };
                    // A window that is still reacting is not one the user left.
                    if ctx2.is_quiet() {
                        return;
                    }
                    if ui.refocus.replace(false) {
                        return;
                    }
                    if !ctx2.state().visible {
                        return;
                    }
                    {
                        let mut a = ctx2.app.borrow_mut();
                        a.on_focus_loss();
                    }
                    ctx2.refresh();
                });
            }
        });
    }

    /// True while keyboard focus is somewhere text goes: the editor, the
    /// search box, a settings field.
    fn typing(&self) -> bool {
        gtk4::prelude::GtkWindowExt::focus(&self.window).is_some_and(|w| {
                w.is::<gtk4::TextView>()
                    || w.is::<gtk4::Text>()
                    || w.dynamic_cast_ref::<gtk4::Editable>().is_some()
            })
    }
}

/// Which command (if any) a key combination means, mapped to what that means
/// in the current view.
///
/// Kept free of widgets so it can be tested without a display.
pub fn action_for(app: &App, combo: &str, typing: bool) -> Option<Action> {
    if !combo.contains('+') && combo != "Escape" && typing {
        return None;
    }
    let cmd = command_for_combo(&app.config.bindings, combo)?;
    let in_library = app.view == View::Library;
    let has_selection = in_library && !app.rows.is_empty();
    Some(match cmd {
        Command::Invoke => Action::Close,
        Command::NewNote => Action::NewNote,
        Command::OpenLibrary => Action::OpenLibrary,
        Command::Settings => Action::OpenSettings,
        Command::Back => Action::Back,
        // Everything below means something in one view only. A command that
        // fired in a view where its action means nothing is a key the user
        // reads as broken, so the view is part of the binding (D22).
        Command::Save if app.view == View::Editor => Action::Save { close: false },
        Command::SaveClose if app.view == View::Editor => Action::Save { close: true },
        Command::Export if app.view == View::Editor => {
            Action::ExportNote(app.ed_id.clone()?)
        }
        Command::Rename if app.view == View::Editor => Action::Rename,
        Command::ToggleDirection if app.view == View::Editor => {
            Action::SetDirection(app.ed_dir.other())
        }
        Command::FocusSearch if in_library => Action::FocusSearch,
        Command::TogglePreviewLines if in_library => {
            Action::SetPreviewLines(if app.config.preview_lines >= 8 {
                1
            } else {
                app.config.preview_lines + 1
            })
        }
        Command::DeleteNote if has_selection => {
            Action::ConfirmDelete(app.rows.get(app.selected)?.id.clone())
        }
        Command::MoveUp if has_selection => Action::MoveSelected(-1),
        Command::MoveDown if has_selection => Action::MoveSelected(1),
        _ => return None,
    })
}

/// Which command, if any, a key combination names.
///
/// Split out from the action mapping so it can be tested against the user's
/// real configuration without a display.
pub fn command_for_combo(
    bindings: &std::collections::BTreeMap<Command, String>,
    combo: &str,
) -> Option<Command> {
    let norm = HotkeySpec::parse(combo).ok()?.normalised();
    bindings.iter().find_map(|(cmd, binding)| {
        let b = HotkeySpec::parse(binding).ok()?.normalised();
        (b == norm).then_some(*cmd)
    })
}

// ---- helpers ---------------------------------------------------------------

/// The message of a caught panic, for the log.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".to_string())
}

/// Set a label's text only when it differs, so an unchanged label does not
/// queue a relayout twenty times a second.
fn set_text(l: &gtk4::Label, s: &str) {
    if l.text().as_str() != s {
        l.set_text(s);
    }
}

fn set_visible(w: &impl IsA<gtk4::Widget>, v: bool) {
    if w.is_visible() != v {
        w.set_visible(v);
    }
}

fn set_class(w: &impl IsA<gtk4::Widget>, class: &str, on: bool) {
    if w.has_css_class(class) != on {
        if on {
            w.add_css_class(class);
        } else {
            w.remove_css_class(class);
        }
    }
}

fn keycap(binding: &str) -> gtk4::Label {
    let l = gtk4::Label::new(Some(&ui::pretty_key(binding)));
    l.add_css_class("kbd");
    // A label otherwise stretches to the full height of the box it is in, so
    // every keycap grew into a tall empty pill.
    l.set_valign(gtk4::Align::Center);
    l
}

/// Pango paragraph direction on the whole widget.
///
/// GTK4 dropped `pango_attr_direction_new`; base direction is a property on
/// the widget and its buffer, and it is what drives Pango's bidi reordering.
/// This is exactly what egui had no equivalent of.
fn set_direction(w: &impl IsA<gtk4::Widget>, dir: Direction) {
    w.set_direction(match dir {
        Direction::Ltr => gtk4::TextDirection::Ltr,
        Direction::Rtl => gtk4::TextDirection::Rtl,
    });
}

/// Append a line to the key log, if it is switched on.
///
/// The switch is a marker file rather than an environment variable: on Nix the
/// process restarts itself with a rebuilt environment, and the variable was
/// being dropped before it reached the stage that does the logging.
fn keylog(line: &str) {
    let Some(dir) = dirs::state_dir() else { return };
    let dir = dir.join("batnotes");
    if !dir.join("keylog").exists() {
        return;
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("keylog.txt"))
    {
        let _ = writeln!(f, "{line}");
    }
}

/// Relative time from the file's mtime. Notes are files, so that is the only
/// timestamp there is — and it is the one the filesystem agrees on.
fn pretty_ago(path: &std::path::Path) -> String {
    let modified = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    let secs = modified.map(|d| d.as_secs()).unwrap_or(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(secs);
    match now.saturating_sub(secs) {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{}m ago", (now - secs) / 60),
        3600..=86399 => format!("{}h ago", (now - secs) / 3600),
        _ => format!("{}d ago", (now - secs) / 86400),
    }
}

// ---- styling ----------------------------------------------------------------

impl Ui {
    /// The visual language. Sizes are quiet and surfaces are flat, but every
    /// interactive edge is rounded and every state change is animated: that
    /// is the difference between a dialog and something that floats.
    ///
    /// Every widget the app uses is named here. That is not decoration: on a
    /// dark desktop session GTK hands the app the dark variant of its theme,
    /// and anything left unstyled comes back in the desktop's colours.
    fn css(&self) -> String {
        let a = self.ctx.state();
        let theme = a.config.theme;
        let p = a.config.palette().clone();
        let c = |s: &str| config::parse_colour(s).map(|c| c.css()).unwrap_or_default();
        let wash = |s: &str, a: f64| {
            config::parse_colour(s)
                .map(|x| {
                    format!(
                        "rgba({},{},{},{a})",
                        (x.r * 255.0) as u8,
                        (x.g * 255.0) as u8,
                        (x.b * 255.0) as u8
                    )
                })
                .unwrap_or_default()
        };
        // Ink on top of the accent. On the dark palette the accent is a pale
        // green, so text on it has to be dark or it disappears.
        let on_accent = if theme == config::Theme::Dark {
            "#10140f"
        } else {
            "#ffffff"
        };
        format!(
            r#"
/* --- the surface ---------------------------------------------------- */
window {{ background: transparent; }}
.root {{
  background: {paper};
  border: 1px solid {rule};
  border-radius: 16px;
  box-shadow: 0 18px 46px {shade}, 0 2px 8px {shade2};
  color: {ink};
}}

/* --- everything the app draws is its own colour --------------------- */
list, .library, list > row, listbox, listboxrow {{
  background: transparent; color: {ink}; padding: 0; border: none;
}}
scrolledwindow {{ background: transparent; border: none; }}
scrolledwindow > undershoot {{ background: transparent; }}
scrolledwindow > scrollbar {{ background: transparent; }}
separator {{ background: transparent; min-height: 1px; min-width: 1px; }}
separator:hover {{ background: {rule}; }}

entry, searchentry, textentry {{
  background: {raised}; color: {ink};
  border: 1px solid {rule}; border-radius: 10px;
  padding: 9px 12px; caret-color: {accent};
  transition: border-color 150ms ease;
}}
entry:focus, searchentry:focus, textentry:focus {{ border-color: {accent}; }}
entry placeholder, searchentry placeholder, textentry placeholder {{ color: {faint}; }}

/* The editor. The inner `text` node is what actually paints the writing
   surface, so naming only the textview left the note area to the theme. */
textview, textview > text, textview > border {{
  background: transparent; background-color: transparent; color: {ink};
}}
textview:focus {{ background: transparent; }}
.note, .writing {{ background: transparent; background-color: transparent; }}

/* Scrollbars and the little controls keep to the palette too. */
scrollbar slider {{ background: {rule}; border-radius: 4px; min-width: 8px; min-height: 8px; }}
scrollbar slider:hover {{ background: {faint}; }}
switch {{ background: {rule}; }}
switch:checked {{ background: {accent}; }}
switch slider {{ background: {raised}; }}

/* --- type ----------------------------------------------------------- */
.brand {{ font-weight: 700; font-size: 14px; color: {ink}; letter-spacing: -0.01em; }}
.subtitle {{ color: {soft}; font-size: 12px; }}
.mono {{ font-family: monospace; font-size: 11px; color: {soft}; }}
.warn {{ color: {danger}; font-size: 11.5px; }}
.ok {{ color: {accent}; font-size: 11.5px; }}
.btn-text {{ font-size: 13px; }}

/* --- chooser -------------------------------------------------------- */
.overline {{
  font-size: 10.5px; font-weight: 750; color: {accent}; letter-spacing: 0.16em;
  margin-top: 6px;
}}
.display {{
  font-family: {serif}; font-weight: 400; font-size: 34px;
  letter-spacing: -0.03em; color: {ink}; margin-top: 10px;
}}
.lede {{ color: {soft}; font-size: 13px; margin-top: 8px; }}

.choice-row {{
  background: transparent; border: none; border-bottom: 1px solid {rule};
  border-radius: 0; padding: 15px 6px; min-height: 76px;
  transition: padding 180ms ease, background 180ms ease;
}}
.choice-row:hover {{ background: {wash}; padding-left: 14px; padding-right: 10px; }}
/* A label stretches to the height of its box, which turned the icon into a
   tall empty pill and the keycap into a tall empty pill beside it. */
.choice-icon {{
  background: {wash}; border-radius: 12px; min-width: 44px; min-height: 44px;
  padding: 0; margin: 0;
}}
.choice-glyph {{ font-size: 18px; color: {accent}; }}
.choice-title {{ font-size: 16px; font-weight: 650; color: {ink}; letter-spacing: -0.02em; }}
.choice-count {{ color: {soft}; font-size: 12.5px; }}
.choice-arrow {{ color: {faint}; font-size: 15px; transition: transform 180ms ease; }}
.choice-row:hover .choice-arrow {{ transform: translateX(4px); color: {accent}; }}

.resume {{
  background: transparent; border: 1px dashed {rule}; border-radius: 10px;
  padding: 10px 12px; margin-top: 16px; transition: border-color 160ms ease, background 160ms ease;
}}
.resume:hover {{ border-color: {accent}; background: {wash}; }}
.resume-title {{ font-size: 12.5px; font-weight: 600; color: {ink}; }}
.resume-meta {{ font-size: 11px; color: {soft}; }}
.resume-icon {{ color: {soft}; font-size: 14px; }}
.resume-arrow {{ color: {soft}; font-size: 13px; }}
.chooser-foot {{ color: {soft}; font-size: 11.5px; margin-top: 18px; }}

/* --- keycaps --------------------------------------------------------- */
.kbd {{
  font-family: monospace; font-size: 10.5px; padding: 4px 7px;
  border-radius: 5px; background: {wash}; color: {ink};
  border: 1px solid {rule}; box-shadow: 0 1px 0 {rule};
}}
.kbd.conflict {{ border-color: {danger}; color: {danger}; }}

/* --- editor --------------------------------------------------------- */
.note {{ font-size: 15px; caret-color: {accent}; }}
.writing {{
  border: 1px solid {rule}; border-radius: 10px;
  transition: border-color 160ms ease;
}}
.writing:focus {{ border-color: {accent}; }}
.name-field {{
  font-family: monospace; font-size: 13px; padding: 5px 9px;
}}

/* --- library -------------------------------------------------------- */
.note-surface {{ background: transparent; }}
.note-row {{
  padding: 11px 10px; border-radius: 10px; border-bottom: 1px solid {rule};
  transition: background 150ms ease, padding 150ms ease;
}}
.note-row:hover {{ background: {wash}; padding-left: 14px; }}
.note-row.selected {{ background: {wash}; border-left: 2px solid {accent}; padding-left: 12px; }}
.note-name {{ font-family: monospace; font-size: 10.5px; color: {faint}; letter-spacing: 0.03em; }}
.note-title {{ font-weight: 650; font-size: 14px; color: {ink}; }}
.note-preview {{ color: {soft}; font-size: 12.5px; }}
.row-delete {{ opacity: 0.55; }}
.note-row:hover .row-delete {{ opacity: 1; }}

.empty-state {{
  background: {wash}; border: 1px dashed {rule}; border-radius: 12px;
  padding: 26px 20px;
}}
.empty-title {{ font-family: {serif}; font-size: 19px; color: {ink}; }}

.badge-rtl, .badge-ltr {{ font-size: 9.5px; font-weight: 700; padding: 2px 7px; border-radius: 6px; }}
.badge-rtl {{ background: {claywash}; color: {clay}; }}
.badge-ltr {{ background: {wash}; color: {soft}; }}

/* --- settings ------------------------------------------------------- */
.settings {{ padding-top: 4px; }}
.setting-row {{
  padding-bottom: 13px; margin-bottom: 13px;
  border-bottom: 1px solid {rule};
}}
.setting-row > label, .setting-row > box {{ min-width: 0; }}
.setting-row:last-child {{ border-bottom: none; }}
.tabbar {{ margin-bottom: 2px; }}
.tabbar > button {{ min-width: 96px; }}
.tab-active {{
  background: {wash}; color: {ink}; border: 1px solid {accent};
  border-radius: 8px; padding: 8px 14px; font-weight: 620;
}}
.segmented {{ background: transparent; }}
.segment {{
  background: {wash}; color: {soft}; border: 1px solid {rule};
  border-radius: 8px; padding: 7px 11px; font-size: 12.5px;
  transition: background 150ms ease, color 150ms ease;
}}
.segment:hover {{ border-color: {accent}; color: {ink}; }}
.segment.on {{ background: {accent}; color: {on_accent}; border-color: {accent}; font-weight: 620; }}
.keys {{ background: transparent; }}
.keys-row {{
  padding: 9px 6px; border-bottom: 1px solid {rule};
  transition: background 150ms ease;
}}
.keys-row:hover {{ background: {wash}; }}

/* --- shared furniture ------------------------------------------------ */
.hintbar {{
  margin-top: 10px; padding: 9px 6px 0; border-top: 1px solid {rule};
}}
.hintbar-empty {{ margin-top: 0; padding-top: 0; border-top: none; }}
.hintlabel {{ color: {soft}; font-size: 11px; }}

.notice {{
  margin: 10px 6px 0; padding: 9px 11px; border-radius: 9px;
  border: 1px solid {rule};
}}
.notice-text {{ font-size: 12px; color: {ink}; }}
.banner {{ background: {wash}; }}
.banner-warn {{ background: {claywash}; border-color: {clay}; }}
.banner-danger {{ background: {dangerwash}; border-color: {danger}; }}

.primary {{
  background: {accent}; color: {on_accent}; border: none; border-radius: 8px;
  padding: 9px 15px; font-weight: 620;
  transition: background 150ms ease, transform 150ms ease;
}}
.primary:hover {{ background: {accentdeep}; }}
.primary:active {{ transform: translateY(1px); }}
.ghost, .flat {{
  background: transparent; border: 1px solid {rule}; color: {ink};
  border-radius: 8px; padding: 8px 12px;
  transition: background 150ms ease, border-color 150ms ease;
}}
.flat {{ border: none; background: transparent; color: {soft}; padding: 6px 9px; }}
.ghost:hover, .flat:hover {{ background: {wash}; border-color: {accent}; color: {ink}; }}
.ghost:disabled, .flat:disabled {{ opacity: 0.4; }}
.danger {{
  background: {danger}; color: #ffffff; border: none; border-radius: 8px;
  padding: 9px 15px; font-weight: 620;
}}
.danger:hover {{ background: {dangerdeep}; }}

/* A toast is a message, not a bar: it was full width with square corners at
   the very bottom, where it read as part of the window frame. */
.toast {{
  background: {accent}; color: {on_accent}; border-radius: 999px;
  padding: 7px 15px; font-size: 12px; margin: 10px 6px 2px;
}}
.conflict {{ background: {dangerwash}; }}
.on {{ background: {accent}; color: {on_accent}; }}

.scrim {{ background: {scrim}; border-radius: 16px; }}
.confirm-panel {{
  background: {raised}; border: 1px solid {rule}; border-radius: 14px;
  padding: 20px; margin: 40px; box-shadow: 0 14px 34px {shade};
}}
.dialog-title {{ font-family: {serif}; font-weight: 400; font-size: 22px; color: {ink}; }}
"#,
            paper = c(&p.paper),
            raised = c(&p.paper_raised),
            ink = c(&p.ink),
            soft = c(&p.ink_soft),
            faint = c(&p.ink_faint),
            accent = c(&p.accent),
            accentdeep = c(&p.accent_deep),
            clay = c(&p.clay),
            rule = c(&p.rule),
            wash = c(&p.wash),
            danger = c(&p.danger),
            claywash = wash(&p.clay, 0.14),
            dangerdeep = c(&p.danger_deep),
            dangerwash = wash(&p.danger, 0.11),
            on_accent = on_accent.to_string(),
            scrim = wash("#0d120f", 0.42),
            shade = wash("#0d120f", 0.22),
            shade2 = wash("#0d120f", 0.10),
            serif = "Georgia, 'DejaVu Serif', 'Noto Serif', serif".to_string(),
        )
    }
}

#[cfg(test)]
mod key_tests {
    use super::{action_for, command_for_combo};
    use crate::config::{Command, Config};

    fn resolve(cfg: &Config, combo: &str) -> Option<Command> {
        command_for_combo(&cfg.bindings, combo)
    }

    /// Every binding must name a command, round-tripping through the syntax
    /// the config is written in.
    #[test]
    fn every_shipped_binding_resolves() {
        let cfg = Config::default();
        for (cmd, binding) in &cfg.bindings {
            let spec = crate::hotkey::HotkeySpec::parse(binding)
                .unwrap_or_else(|_| panic!("{binding:?} should parse"));
            // One command per key (D22), so the round trip has one answer.
            assert!(
                resolve(&cfg, &spec.normalised()).is_some(),
                "{cmd:?} should resolve from {binding:?}"
            );
        }
    }

    #[test]
    fn the_essentials_resolve_from_what_gtk_reports_for_those_keys() {
        let cfg = Config::default();
        // Escape, New note, Save & close, My notes (SRS F4: Alt-A / Alt-B).
        assert_eq!(resolve(&cfg, "Escape"), Some(Command::Back));
        assert_eq!(resolve(&cfg, "Alt+A"), Some(Command::NewNote));
        assert_eq!(resolve(&cfg, "Ctrl+Enter"), Some(Command::SaveClose));
        assert_eq!(resolve(&cfg, "Ctrl+S"), Some(Command::Save));
        assert_eq!(resolve(&cfg, "Alt+B"), Some(Command::OpenLibrary));
        assert_eq!(resolve(&cfg, "Ctrl+R"), Some(Command::Rename));
        // No command is bound to a bare letter any more.
        assert_eq!(resolve(&cfg, "A"), None);
        assert_eq!(resolve(&cfg, "B"), None);
    }

    #[test]
    fn a_key_only_fires_in_the_view_where_it_means_something() {
        let d = tempfile::tempdir().unwrap();
        let mut cfg = Config::default();
        cfg.roots = vec![crate::config::Root::new(d.path().join("notes"))];
        let mut app = crate::app::App::for_test(cfg, d.path().join("config.toml"));
        app.new_draft();
        app.ed_text = "a note".into();
        app.save(false);
        let id = app.order[0].clone();

        // In the library, Ctrl+S is not a save: there is nothing to save.
        app.dispatch(crate::ui::Action::OpenLibrary);
        assert_eq!(action_for(&app, "Ctrl+S", false), None);
        // In the editor it is.
        app.dispatch(crate::ui::Action::OpenNote(id));
        assert_eq!(action_for(&app, "Ctrl+S", false), Some(crate::ui::Action::Save { close: false }));
        assert_eq!(action_for(&app, "Ctrl+R", false), Some(crate::ui::Action::Rename));
        // Renaming is editor-only, and Ctrl+R in the list means nothing.
        app.dispatch(crate::ui::Action::OpenLibrary);
        assert_eq!(action_for(&app, "Ctrl+R", false), None);
    }

    #[test]
    fn the_live_user_config_resolves() {
        let path = crate::config::config_path();
        let Ok(loaded) = Config::load(&path) else {
            return;
        };
        let cfg = loaded.config;
        for (cmd, binding) in &cfg.bindings {
            let spec = crate::hotkey::HotkeySpec::parse(binding)
                .unwrap_or_else(|_| panic!("{binding:?} should parse"));
            // The user's own config must round-trip the same way.
            let got = resolve(&cfg, &spec.normalised());
            assert!(got.is_some(), "{cmd:?} should resolve from {binding:?}");
        }
    }
}

#[cfg(test)]
mod window_tests {
    use super::*;
    use crate::app::App;
    use crate::ui::Tab;

    /// A real window on whatever display this process has, or `None` when
    /// there is none — a CI job without a display skips rather than fails.
    fn headless_ui(dir: &std::path::Path) -> Option<Rc<Ui>> {
        if gtk4::init().is_err() {
            return None;
        }
        let mut cfg = crate::config::Config::default();
        cfg.roots = vec![crate::config::Root::new(dir.join("notes"))];
        let app = App::for_test(cfg, dir.join("config.toml"));
        let window = gtk4::Window::builder()
            .title("batnotes")
            .default_width(620)
            .default_height(470)
            .build();
        Some(build(app, window))
    }

    /// D20. The state machine is covered by unit tests; nothing covered the
    /// widgets. Several of the last round of bugs — nothing focused in the
    /// list, a `Ref` outliving an `if let` around `act`, the confirmation
    /// pinned to the top — only appeared once a window existed. Building one,
    /// ticking, and dispatching every widget-bearing action is what makes
    /// those reproducible without a person watching.
    #[test]
    fn the_window_builds_and_survives_every_action() {
        let d = tempfile::tempdir().unwrap();
        let Some(ui) = headless_ui(d.path()) else {
            eprintln!("no display available: skipping the window test");
            return;
        };
        ui.tick();

        // Typing goes through the real TextView, as it does for a user.
        ui.ctx.act(Action::NewNote);
        ui.tick();
        ui.editor
            .view
            .buffer()
            .set_text("Grocery list for Friday\n- bread");
        ui.tick();
        assert_eq!(
            ui.editor.name.text().as_str(),
            "grocery-list-for-friday",
            "the name field previews the file name the note will get"
        );
        ui.ctx.act(Action::Save { close: true });
        ui.tick();
        assert!(
            d.path().join("notes/grocery-list-for-friday.txt").exists(),
            "saving writes the note under its readable name"
        );

        let id = ui.ctx.state().order.first().cloned().expect("one note");
        let root = d.path().join("notes");
        let actions = vec![
            Action::OpenLibrary,
            Action::Select(0),
            Action::ConfirmDelete(id.clone()),
            Action::DismissConfirm,
            Action::MoveSelected(1),
            Action::SetQuery("grocer".into()),
            Action::FocusSearch,
            Action::OpenNote(id.clone()),
            Action::SetDirection(Direction::Ltr),
            Action::Rename,
            Action::SetName("Renamed by hand".into()),
            Action::Save { close: false },
            Action::OpenSettings,
            Action::SelectTab(Tab::Keys),
            Action::SelectTab(Tab::Storage),
            Action::ToggleRoot(root.clone()),
            Action::ToggleRoot(root),
            Action::SelectTab(Tab::General),
            Action::SetTheme(config::Theme::Dark),
            Action::SetPreviewLines(5),
            Action::SetFocusLoss(FocusLoss::Prompt),
            Action::SetFsync(false),
            Action::SetKeepAbove(false),
            Action::SetUsePortal(false),
            Action::SetAutostart(false),
            Action::SetBinding(Command::Save, "Ctrl+Shift+S".into()),
            Action::ResetBindings,
            Action::RebuildIndex,
            Action::SetDefaultDirection(Direction::Ltr),
            Action::Back,
            Action::OpenLibrary,
            Action::Back,
            Action::Close,
            Action::DismissToast,
            Action::DismissError,
            Action::DismissWarning,
            Action::DismissPrompt,
            Action::PromptAction(ui::PROMPT_STAY.into()),
        ];
        for a in actions {
            ui.ctx.act(a);
            ui.tick();
        }

        // The name field's edit reached the disk: the note is now the file the
        // user asked for, and the old name is gone.
        assert!(
            d.path().join("notes/renamed-by-hand.txt").exists(),
            "renaming from the name field renames the file"
        );
        assert!(
            !d.path().join("notes/grocery-list-for-friday.txt").exists(),
            "and does not leave the old one behind"
        );
    }
}
