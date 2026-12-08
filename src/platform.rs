//! Platform glue: the crash log, and the one desktop-specific nicety
//! (KWin keep-above). Everything else GTK already does on every platform.
//!
//! This file used to re-exec the process with a hand-built LD_LIBRARY_PATH
//! scanned out of /nix/store, and retry under XWayland. That was for winit,
//! which dlopens X11/GL/wayland at runtime. GTK is linked normally, so the
//! loader finds it like any other library and none of that applies.

/// Where crash reports are written.
fn crash_log_path() -> std::path::PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("batnotes/crash.log")
}

/// Record every panic to a file as well as stderr.
///
/// A daemon is usually launched by the desktop, not from a terminal, so stderr
/// goes nowhere. Without this a panic is only observable as a core dump.
pub fn install_panic_log() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let path = crash_log_path();
        let mut report = String::new();
        report.push_str(&format!(
            "\n---- batnotes panic at {} ----\n{info}\n",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        ));
        report.push_str(&format!("{}\n", std::backtrace::Backtrace::force_capture()));
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = f.write_all(report.as_bytes());
        }
        previous(info);
    }));
}

/// Keep the overlay above other windows.
///
/// GTK4 has no always-on-top API, and on Wayland a client cannot ask for one:
/// the compositor owns stacking. KWin, however, exposes `keepAbove` through
/// its scripting API, so we install a three-line script that applies it to
/// our own window whenever it appears. Returns whether it took effect, so the
/// setting can honestly report that it did nothing on this desktop.
#[cfg(target_os = "linux")]
pub fn apply_keep_above(title: &str) -> bool {
    let Some(state) = dirs::state_dir() else {
        return false;
    };
    let _ = std::fs::create_dir_all(&state);
    let path = state.join("batnotes-keep-above.js");
    // Matched on the caption, which we set to the app name. Matching the
    // resource class instead would catch every other GTK4 program on the
    // desktop, since they all report "GTK Application".
    let script = format!(
        "function batnotesAbove(w) {{\n\
         \x20   if (w.caption === {title:?}) {{ w.keepAbove = true; }}\n\
         }}\n\
         workspace.windowList().forEach(batnotesAbove);\n\
         workspace.clientAdded.connect(batnotesAbove);\n"
    );
    if std::fs::write(&path, script).is_err() {
        return false;
    }
    let Ok(conn) = zbus::blocking::Connection::session() else {
        return false;
    };
    let iface: zbus_names::InterfaceName =
        "org.kde.kwin.Scripting".try_into().unwrap();
    let Ok(proxy) = zbus::blocking::Proxy::new(
        &conn,
        "org.kde.KWin",
        "/Scripting",
        iface,
    ) else {
        return false;
    };
    let file = path.to_string_lossy().to_string();
    // Reloading is how the rule is re-applied: the script only walks the
    // current window list, and our window already exists by the time we show
    // it, so clientAdded will not fire for it again.
    let _: zbus::Result<bool> = proxy.call("unloadScript", &"batnotes-keep-above");
    // loadScript returns the new script id; start returns nothing. Decoding
    // start as a bool fails and would silently read as "not supported".
    let loaded: zbus::Result<i32> =
        proxy.call("loadScript", &(file.as_str(), "batnotes-keep-above"));
    if loaded.is_err() {
        return false;
    }
    let started: zbus::Result<()> = proxy.call("start", &());
    started.is_ok()
}

/// No KWin outside Linux. macOS and Windows stack a focused, just-presented
/// window on top already, which is all the overlay needs.
#[cfg(not(target_os = "linux"))]
pub fn apply_keep_above(_title: &str) -> bool {
    false
}

// ---- autostart (D17) -------------------------------------------------------

/// Where the desktop looks for programs to start at login.
#[cfg(target_os = "linux")]
fn autostart_path() -> Option<std::path::PathBuf> {
    Some(dirs::config_dir()?.join("autostart/batnotes.desktop"))
}

/// Starting at login is only wired up where it is a file in a known place.
/// macOS and Windows would each need their own mechanism (a LaunchAgent, a
/// registry value), and neither is worth writing blind.
pub fn autostart_supported() -> bool {
    cfg!(target_os = "linux")
}

pub fn autostart_enabled() -> bool {
    #[cfg(target_os = "linux")]
    {
        autostart_path().map(|p| p.exists()).unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Write or remove the login entry. It is its own switch, not a side effect of
/// the shortcut button, so it can be seen and reversed.
pub fn set_autostart(on: bool) -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let path = autostart_path()
            .ok_or_else(|| anyhow::anyhow!("no XDG config directory"))?;
        if !on {
            if path.exists() {
                std::fs::remove_file(&path)?;
            }
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let exe = std::env::current_exe()?;
        std::fs::write(
            &path,
            format!(
                "[Desktop Entry]\nType=Application\nName=Batnotes\nComment=Start the notes overlay in the background\nExec={}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
                exe.display()
            ),
        )?;
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = on;
        anyhow::bail!("starting at login is not implemented on this platform")
    }
}
