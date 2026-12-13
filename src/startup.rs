//! Start-up failures that would otherwise go unseen: a Windows GUI program has no console, so
//! an error from creating the window, or a panic on the UI thread, ended TMOP without a word
//! (#46). They are now shown in a message box (on Linux and macOS printed to stderr) and
//! appended to `startup-error.log` in TMOP's data folder, for bug reports. Without a graphics
//! driver Windows has no usable OpenGL; the server package brings Mesa's (see [`SERVER_ASSET`]).

use std::io::Write;
use std::path::PathBuf;

/// `startup-error.log` in TMOP's data folder (Windows: `%LOCALAPPDATA%\TMOP`).
pub fn log_path() -> PathBuf {
    crate::platform::data_dir().join("startup-error.log")
}

/// The server package for Windows x64: `TMOP.exe` with Mesa's software OpenGL (`opengl32.dll`
/// and `libgallium_wgl.dll`) next to it, for machines without a graphics driver (#46).
pub const SERVER_ASSET: &str = "TMOP-windows-x64-server.zip";

/// Whether Mesa's `opengl32.dll` sits next to TMOP.exe, as in the server package. Windows loads
/// it from there in place of its own OpenGL 1.1.
#[cfg(windows)]
fn mesa_beside_exe() -> bool {
    std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("libgallium_wgl.dll").is_file())).unwrap_or(false)
}

/// In the server package, makes Mesa draw with llvmpipe, its software renderer. Mesa would
/// otherwise try its Direct3D 12 driver first, which needs `dxil.dll` and ended TMOP on a test
/// machine. Must run before the window is created; a `GALLIUM_DRIVER` or `LP_NUM_THREADS` the
/// user set wins.
pub fn software_opengl() {
    #[cfg(windows)]
    if mesa_beside_exe() {
        if std::env::var_os("GALLIUM_DRIVER").is_none() {
            std::env::set_var("GALLIUM_DRIVER", "llvmpipe");
        }
        if std::env::var_os("LP_NUM_THREADS").is_none() {
            let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
            std::env::set_var("LP_NUM_THREADS", llvmpipe_threads(cpus).to_string());
        }
    }
}

/// Rasterizer threads for llvmpipe. Mesa starts one per logical CPU (and as many for compute),
/// all woken for every frame; TMOP's window gains nothing from more than a few, and on a
/// many-core server the rest only add wake-ups and contend with the server's own work (#46).
#[cfg_attr(not(windows), allow(dead_code))]
fn llvmpipe_threads(cpus: usize) -> usize {
    cpus.clamp(1, 4)
}

/// Whether `renderer` (OpenGL's `GL_RENDERER`) is a software renderer that draws on the CPU:
/// Mesa's llvmpipe (TMOP's server package, Linux machines without a GPU driver), softpipe or
/// swrast, Mesa on Windows' WARP (Microsoft Basic Render Driver), or Google's SwiftShader.
/// Every frame there costs tens of milliseconds of CPU time.
pub fn is_software_renderer(renderer: &str) -> bool {
    let r = renderer.to_ascii_lowercase();
    ["llvmpipe", "softpipe", "swrast", "swiftshader", "basic render driver"].iter().any(|k| r.contains(k))
}

/// Where TMOP runs, as far as the OpenGL hint is concerned.
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(dead_code)] // each build makes only its own variant; the tests use all of them
enum Platform {
    /// `server_package`: offer the server package (Windows x64, and this is not it already).
    Windows { server_package: bool },
    /// `wayland`: a Wayland session, where winit opens a Wayland window.
    Linux { wayland: bool },
    /// macOS and the rest: no hint.
    Other,
}

impl Platform {
    #[cfg(windows)]
    fn current() -> Self {
        Platform::Windows { server_package: cfg!(target_arch = "x86_64") && !mesa_beside_exe() }
    }

    #[cfg(target_os = "linux")]
    fn current() -> Self {
        Platform::Linux { wayland: crate::platform::is_wayland() }
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    fn current() -> Self {
        Platform::Other
    }
}

/// The OpenGL hint, when `error` looks like the window's OpenGL context or surface failed.
fn opengl_hint(error: &str) -> Option<String> {
    hint_for(error, Platform::current())
}

fn hint_for(error: &str, platform: Platform) -> Option<String> {
    let e = error.to_ascii_lowercase();
    if !["opengl", "glutin", "wgl", "glsl", "shader", "gl context", "pixel format", "egui_glow"].iter().any(|k| e.contains(k)) {
        return None;
    }
    match platform {
        // Without a graphics driver Windows offers only OpenGL 1.1, the usual cause there (#46).
        Platform::Windows { server_package } => {
            let mut hint = String::from("TMOP draws its window with OpenGL 2.0 or newer. Without a graphics driver (for example a server without a graphics card, or a virtual machine with the Microsoft Basic Display Adapter), Windows offers only OpenGL 1.1.");
            if server_package {
                hint.push_str(&format!(
                    "\n\nUse the server package of TMOP instead. It brings its own OpenGL that draws on the CPU, so it also works without a graphics driver:\nhttps://github.com/{}/releases/latest/download/{SERVER_ASSET}\n\nOr install the graphics driver, or turn on GPU acceleration for the virtual machine.",
                    crate::engine::RELEASE_REPO
                ));
            } else {
                hint.push_str(" Install the graphics driver, or turn on GPU acceleration for the virtual machine, and start TMOP again.");
            }
            Some(hint)
        }
        // Mesa draws on the CPU where there is no driver, so here it is a missing library or a
        // driver without EGL for Wayland more likely than an OpenGL version.
        Platform::Linux { wayland } => {
            let mut hint = String::from("TMOP could not set up OpenGL for its window (it uses EGL, or GLX on X11). Check that the OpenGL libraries of your graphics driver are installed: libEGL.so.1 and libGL.so.1, and on Wayland libwayland-egl.so.1.");
            if wayland {
                hint.push_str("\n\nTo use X11 through XWayland instead of Wayland, start TMOP with WAYLAND_DISPLAY empty, for example: WAYLAND_DISPLAY= tmop");
            }
            Some(hint)
        }
        Platform::Other => None,
    }
}

/// The message for a failure: what went wrong, the OpenGL hint if it applies, and the log file.
pub fn message(error: &str) -> String {
    message_for(error, opengl_hint(error))
}

fn message_for(error: &str, hint: Option<String>) -> String {
    let mut m = format!("TMOP could not start.\n\n{error}");
    if let Some(h) = hint {
        m.push_str("\n\n");
        m.push_str(&h);
    }
    m.push_str(&format!("\n\nThis message is also saved in {}.", log_path().display()));
    m
}

/// Appends `error` to the log with the time and TMOP's version and shows [`message`].
pub fn report(error: &str) {
    append_log(error);
    show(&message(error));
}

fn append_log(error: &str) {
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let (y, mo, d, h, mi, s) = crate::platform::local_time();
    let line = format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} TMOP {} ({} {}): {error}\n", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

#[cfg(windows)]
fn show(text: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (text, title) = (wide(text), wide(crate::APP_NAME));
    // SAFETY: both strings are NUL-terminated and alive for the call; no owner window.
    unsafe {
        MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONERROR);
    }
}

#[cfg(not(windows))]
fn show(text: &str) {
    eprintln!("{text}");
}

/// Logs every panic; one on the main (UI) thread is also shown, since it ends TMOP. Panics on
/// worker threads only end that worker, so they are logged without a message box.
pub fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let what = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into());
        let at = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
        let error = format!("panic in thread {name}: {what}{at}");
        append_log(&error);
        if name == "main" {
            show(&message(&error));
        }
        default(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llvmpipe_gets_a_few_threads_at_most() {
        assert_eq!(llvmpipe_threads(1), 1);
        assert_eq!(llvmpipe_threads(2), 2);
        assert_eq!(llvmpipe_threads(4), 4);
        assert_eq!(llvmpipe_threads(32), 4);
        // available_parallelism never reports 0, but 0 would turn llvmpipe's threading off.
        assert_eq!(llvmpipe_threads(0), 1);
    }

    #[test]
    fn software_renderers_are_recognised() {
        assert!(is_software_renderer("llvmpipe (LLVM 21.1.0, 256 bits)"));
        assert!(is_software_renderer("Gallium 0.4 on softpipe"));
        assert!(is_software_renderer("Software Rasterizer (swrast)"));
        assert!(is_software_renderer("Google SwiftShader"));
        assert!(!is_software_renderer("NVIDIA GeForce RTX 4080/PCIe/SSE2"));
        assert!(!is_software_renderer("AMD Radeon(TM) Graphics"));
        assert!(is_software_renderer("D3D12 (Microsoft Basic Render Driver)"));
        assert!(!is_software_renderer(""));
    }

    #[test]
    fn opengl_failures_get_the_driver_hint() {
        assert!(message("Glutin error: Could not create OpenGL context").starts_with("TMOP could not start.\n\nGlutin error"));
        #[cfg(any(windows, target_os = "linux"))]
        assert!(message("egui_glow requires a GLSL version of at least 1.20").contains("graphics driver"));
        #[cfg(all(windows, target_arch = "x86_64"))]
        assert!(message("Could not create OpenGL context").contains(SERVER_ASSET));
        let other = message("Settings folder is not writable");
        assert!(other.starts_with("TMOP could not start.") && !other.contains("OpenGL") && other.contains("startup-error.log"));
    }

    const WAYLAND_224: &str = "glutin error: provided native window is not supported";
    const X11_224: &str = "glutin error: [3005] argument does not name a valid config";

    #[test]
    fn windows_gets_the_opengl_1_1_hint() {
        let with_server = hint_for("Glutin error: Could not create OpenGL context", Platform::Windows { server_package: true }).unwrap();
        assert!(with_server.contains("OpenGL 1.1") && with_server.contains(SERVER_ASSET));
        let plain = hint_for("Glutin error: Could not create OpenGL context", Platform::Windows { server_package: false }).unwrap();
        assert!(plain.contains("OpenGL 1.1") && !plain.contains(SERVER_ASSET) && plain.contains("graphics driver"));
        assert_eq!(hint_for("Settings folder is not writable", Platform::Windows { server_package: true }), None);
    }

    /// #224: on Linux the Windows text (OpenGL 1.1, Basic Display Adapter) was shown.
    #[test]
    fn linux_never_gets_the_windows_hint() {
        for error in [WAYLAND_224, X11_224, "egui_glow requires a GLSL version of at least 1.20"] {
            for wayland in [false, true] {
                let hint = hint_for(error, Platform::Linux { wayland }).unwrap();
                assert!(!hint.contains("OpenGL 1.1") && !hint.contains("Windows") && !hint.contains("Basic Display") && !hint.contains(SERVER_ASSET), "{hint}");
                assert!(hint.contains("libEGL.so.1"), "{hint}");
                assert_eq!(hint.contains("WAYLAND_DISPLAY= "), wayland, "{hint}");
            }
        }
        assert_eq!(hint_for("Settings folder is not writable", Platform::Linux { wayland: true }), None);
    }

    #[test]
    fn other_systems_get_no_hint() {
        assert_eq!(hint_for(WAYLAND_224, Platform::Other), None);
        let m = message_for(WAYLAND_224, None);
        assert!(m.starts_with("TMOP could not start.\n\nglutin error") && !m.contains("OpenGL 1.1") && m.contains("startup-error.log"));
    }
}
