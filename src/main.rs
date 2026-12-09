use std::time::Duration;

use anyhow::Result;
use batnotes::app::App;
use batnotes::hotkey;
use batnotes::platform;
use batnotes::ui::gtk;
use gtk4::glib;

// Keep the UI alive for the life of the process. The overlay outlives having
// no visible window, so the window is created once and only ever hidden.
thread_local! {
    static UI: std::cell::RefCell<Option<std::rc::Rc<gtk::Ui>>> =
        const { std::cell::RefCell::new(None) };
}

fn main() -> Result<()> {
    platform::install_panic_log();

    // The XDG portals identify a host application by a reverse-DNS id, and
    // GNOME 49/50 discard any bind request from one that is not. Setting the
    // program name here is what makes the portal see
    // `io.github.sykhayyat.batnotes` rather than a bare `batnotes`.
    glib::set_prgname(Some("io.github.sykhayyat.batnotes"));

    // Single instance. A second `batnotes --show` — which is what the desktop
    // shortcut launches — hands the request to the running daemon and exits.
    let listener = hotkey::serve_single_instance()?;
    if listener.is_none() {
        return Ok(());
    }
    if let Some(l) = listener {
        hotkey::publish_listener(l);
    }

    // GTK initialises the display backend; everything that touches widgets has
    // to come after this.
    gtk4::init().map_err(|_| anyhow::anyhow!("gtk::init failed — no display available"))?;

    let state = App::new()?;
    let window = gtk4::Window::builder()
        .title("batnotes")
        .default_width(620)
        .default_height(470)
        .resizable(true)
        .build();

    let ui = gtk::build(state, window);
    UI.with(|slot| *slot.borrow_mut() = Some(ui.clone()));

    // `batnotes --show` on a cold start has to open the overlay itself: the
    // request normally travels over the single-instance socket, and there is
    // no other instance to ask.
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--show-notes") {
        ui.first_launch(hotkey::ShowRequest::Library);
    } else if args.iter().any(|a| a == "--show") {
        ui.first_launch(hotkey::ShowRequest::Toggle);
    }


    // Hotkey events, search results, toast expiry and focus loss all arrive
    // through this tick, so the daemon keeps working while hidden.
    glib::timeout_add_local(Duration::from_millis(50), move || {
        ui.clone().tick();
        glib::ControlFlow::Continue
    });
    if std::env::var_os("BATNOTES_DEBUG_UI").is_some() {
        eprintln!("batnotes: glib main loop running, tick scheduled");
    }

    // `MainLoop::new(None, ..)` runs the default context, where GTK and the
    // tick live, and blocks in poll() between events instead of waking every
    // 8 ms to spin.
    glib::MainLoop::new(None, false).run();
    Ok(())
}