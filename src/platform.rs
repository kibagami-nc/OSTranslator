//! Réglages de fenêtre propres à chaque OS.

use anyhow::Result;
use raw_window_handle::HasWindowHandle;

/// À appeler en tout début de `main`, avant toute énumération d'écran.
///
/// Windows : rend le processus « per-monitor DPI aware ». Sinon, sur un écran à 125 %
/// ou plus, la capture et les coordonnées des écrans sont virtualisées (mises à l'échelle).
/// Le build release n'a pas de console (sous-système « windows ») : lancé depuis un
/// terminal, on se rattache à la console parente pour que `--help`, `--once`,
/// `--install-libretranslate`, les logs et les erreurs y apparaissent.
#[cfg(windows)]
pub fn init_process() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    // Échoue sans conséquence si la sensibilité DPI est déjà définie (manifeste).
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if !cfg!(debug_assertions) && unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok() {
        HAS_CONSOLE.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(not(windows))]
pub fn init_process() {}

#[cfg(windows)]
static HAS_CONSOLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Affiche une erreur fatale. Lancée depuis le menu Démarrer ou un raccourci, l'application
/// n'a pas de terminal où écrire : l'erreur s'affiche alors dans une boîte de dialogue
/// (Windows) ou une notification (Linux).
pub fn report_fatal_error(msg: &str) {
    eprintln!("erreur : {msg}");
    #[cfg(windows)]
    if cfg!(not(debug_assertions)) && !HAS_CONSOLE.load(std::sync::atomic::Ordering::Relaxed) {
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        use windows::core::HSTRING;
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(msg),
                &HSTRING::from("OSTranslator"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    #[cfg(not(windows))]
    {
        use std::io::IsTerminal;
        if !std::io::stderr().is_terminal() {
            let _ = std::process::Command::new("notify-send")
                .args(["--app-name=OSTranslator", "--icon=ostranslator"])
                .args(["OSTranslator", msg])
                .status();
        }
    }
}

/// Prépare la fenêtre overlay. Renvoie `true` si l'OS l'exclut des captures d'écran.
#[cfg(windows)]
pub fn prepare_overlay(window: &impl HasWindowHandle) -> Result<bool> {
    use anyhow::bail;
    use raw_window_handle::RawWindowHandle;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
    };

    let RawWindowHandle::Win32(handle) = window.window_handle()?.as_raw() else {
        bail!("handle de fenêtre non Win32");
    };
    let hwnd = HWND(handle.hwnd.get() as *mut core::ffi::c_void);

    // Jamais de focus, absente d'Alt+Tab.
    #[cfg(target_pointer_width = "64")]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        };
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            ex | (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0) as isize,
        );
    }

    // Windows 10 2004+ : la fenêtre reste visible à l'écran mais disparaît des captures,
    // donc l'OCR ne relit jamais la traduction.
    match unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) } {
        Ok(()) => Ok(true),
        Err(e) => {
            tracing::warn!("exclusion de capture indisponible ({e}), passage en mode hide");
            Ok(false)
        }
    }
}

/// Linux (X11/Wayland) n'a pas d'équivalent standard : on masque l'overlay avant chaque capture.
#[cfg(not(windows))]
pub fn prepare_overlay(_window: &impl HasWindowHandle) -> Result<bool> {
    Ok(false)
}
