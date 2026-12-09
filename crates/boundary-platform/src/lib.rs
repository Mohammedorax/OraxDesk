use anyhow::{Context, Result, ensure};
#[cfg(windows)]
mod audio;

use boundary_session::{Button, Desktop, Frame, Input, Key};
use enigo::{Axis, Coordinate, Direction, Enigo, Keyboard, Mouse, Settings};
use xcap::Monitor;

#[cfg(windows)]
pub mod system;

/// Keep the clipboard owner alive on platforms with selection ownership.
pub fn copy_files_to_clipboard(paths: &[std::path::PathBuf]) -> anyhow::Result<()> {
    static OWNER: std::sync::Mutex<Option<arboard::Clipboard>> = std::sync::Mutex::new(None);
    let mut owner = OWNER
        .lock()
        .map_err(|_| anyhow::anyhow!("Clipboard unavailable"))?;
    if owner.is_none() {
        *owner = Some(arboard::Clipboard::new()?);
    }
    owner
        .as_mut()
        .expect("clipboard owner initialized")
        .set()
        .file_list(paths)?;
    Ok(())
}

pub fn clipboard_file_paths() -> Result<Vec<std::path::PathBuf>, arboard::Error> {
    match arboard::Clipboard::new()?.get().file_list() {
        Err(arboard::Error::ContentNotAvailable) => Ok(Vec::new()),
        result => result,
    }
}

/// Attach this thread to the desktop with the input, where that matters.
fn on_input_desktop() {
    #[cfg(windows)]
    system::on_input_desktop();
}

#[derive(Clone)]
pub struct Display {
    pub id: u32,
    pub name: String,
}
/// Make this process see physical pixels on a scaled Windows display.
///
/// Windows gives a process that has not declared DPI awareness a scaled down
/// screen and rescales its coordinates. Capture then reports physical pixels
/// while a pointer move is read as scaled ones, so on a 200% display a click at
/// a quarter of the way across landed half way across. The support app's window
/// declared awareness by accident of its toolkit; a background host does not
/// have one, so it is declared here, once, for whatever process uses this
/// crate. Declaring it again, or after a toolkit did, is refused by Windows and
/// harmless.
fn dpi_aware() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
        };
        static ONCE: std::sync::Once = std::sync::Once::new();
        // SAFETY: a process wide setting with no pointers passed.
        ONCE.call_once(|| unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        });
    }
}

pub fn displays() -> Result<Vec<Display>> {
    dpi_aware();
    Monitor::all()?
        .into_iter()
        .map(|m| {
            Ok(Display {
                id: m.id()?,
                name: format!("{} ({} × {})", m.name()?, m.width()?, m.height()?),
            })
        })
        .collect()
}
pub fn open(id: u32) -> Result<Box<dyn Desktop>> {
    dpi_aware();
    ensure!(
        screen_permission(),
        "Allow this app in System Settings > Privacy & Security > Screen & System Audio Recording, then reopen the app"
    );
    let monitor = Monitor::all()?
        .into_iter()
        .find(|m| m.id().ok() == Some(id))
        .context("The selected display is no longer connected")?;
    Ok(Box::new(NativeDesktop {
        monitor,
        enigo: None,
        buttons: Vec::new(),
        keys: Vec::new(),
        clipboard: None,
        #[cfg(windows)]
        audio: None,
    }))
}
struct NativeDesktop {
    monitor: Monitor,
    enigo: Option<Enigo>,
    buttons: Vec<Button>,
    keys: Vec<Key>,
    clipboard: Option<arboard::Clipboard>,
    #[cfg(windows)]
    audio: Option<cpal::Stream>,
}
impl NativeDesktop {
    fn clipboard_device(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        self.clipboard.as_mut()
    }

    fn injector(&mut self) -> Result<&mut Enigo> {
        ensure!(
            input_permission(),
            "Allow this app in System Settings > Privacy & Security > Accessibility to use control"
        );
        if self.enigo.is_none() {
            self.enigo = Some(Enigo::new(&Settings {
                open_prompt_to_get_permissions: false,
                ..Settings::default()
            })?);
        }
        self.enigo.as_mut().context("Input is unavailable")
    }
}
impl Desktop for NativeDesktop {
    fn capture_factory(&self) -> Result<Option<boundary_session::CaptureFactory>> {
        let display_id = self.monitor.id()?;
        Ok(Some(Box::new(move || open(display_id))))
    }

    fn clipboard(&mut self) -> Option<String> {
        self.clipboard_device()?.get_text().ok()
    }

    fn set_clipboard(&mut self, text: String) -> bool {
        let Some(clipboard) = self.clipboard_device() else {
            return false;
        };
        let mut result = clipboard.set_text(text.as_str());
        // A Windows application can briefly hold the clipboard open.
        // Finish the write before the desktop loop processes the paste keys.
        for _ in 0..4 {
            if !matches!(result, Err(arboard::Error::ClipboardOccupied)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
            result = clipboard.set_text(text.as_str());
        }
        result.is_ok()
    }

    fn stop_clipboard(&mut self) {
        self.clipboard = None;
    }

    #[cfg(windows)]
    fn start_audio(&mut self, tx: boundary_session::AudioSender) -> Result<()> {
        self.audio = Some(audio::start(tx)?);
        Ok(())
    }

    #[cfg(windows)]
    fn stop_audio(&mut self) {
        self.audio = None;
    }

    fn capture(&mut self) -> Result<Frame> {
        on_input_desktop();
        let pixels = self
            .monitor
            .capture_image()
            .context("Screen capture failed. Check Screen Recording permission")?;
        let image = image::DynamicImage::ImageRgba8(pixels);
        let image = if image.width() > 1920 || image.height() > 1200 {
            image.resize(1920, 1200, image::imageops::FilterType::Triangle)
        } else {
            image
        };
        let image = image.into_rgba8();
        Ok(Frame {
            captured_ms: None,
            width: image.width(),
            height: image.height(),
            rgba: image.into_raw(),
        })
    }
    fn input(&mut self, input: Input) -> Result<()> {
        input.validate()?;
        on_input_desktop();
        match input {
            Input::Move { x, y } => {
                // xcap reports macOS display bounds in points, matching CGEvent coordinates.
                let px = self.monitor.x()?
                    + (x * self.monitor.width()?.saturating_sub(1) as f32).round() as i32;
                let py = self.monitor.y()?
                    + (y * self.monitor.height()?.saturating_sub(1) as f32).round() as i32;
                self.injector()?.move_mouse(px, py, Coordinate::Abs)?;
            }
            Input::Button { button, down } => {
                self.injector()?
                    .button(native_button(button), direction(down))?;
                self.buttons.retain(|b| *b != button);
                if down {
                    self.buttons.push(button);
                }
            }
            Input::Key { key, down } => {
                self.injector()?.key(native_key(key), direction(down))?;
                self.keys.retain(|k| *k != key);
                if down {
                    self.keys.push(key);
                }
            }
            Input::Text(text) => self.injector()?.text(&text)?,
            Input::Scroll { lines } => self.injector()?.scroll(lines, Axis::Vertical)?,
            Input::Release => self.release(),
        }
        Ok(())
    }
    fn release(&mut self) {
        if let Some(enigo) = self.enigo.as_mut() {
            for button in self.buttons.drain(..) {
                let _ = enigo.button(native_button(button), Direction::Release);
            }
            for key in self.keys.drain(..).rev() {
                let _ = enigo.key(native_key(key), Direction::Release);
            }
        }
    }
}
impl Drop for NativeDesktop {
    fn drop(&mut self) {
        self.release();
    }
}
fn direction(down: bool) -> Direction {
    if down {
        Direction::Press
    } else {
        Direction::Release
    }
}
fn native_button(button: Button) -> enigo::Button {
    match button {
        Button::Left => enigo::Button::Left,
        Button::Middle => enigo::Button::Middle,
        Button::Right => enigo::Button::Right,
    }
}
fn native_key(key: Key) -> enigo::Key {
    use enigo::Key as E;
    match key {
        Key::Enter => E::Return,
        Key::Tab => E::Tab,
        Key::Escape => E::Escape,
        Key::Backspace => E::Backspace,
        Key::Delete => E::Delete,
        Key::Left => E::LeftArrow,
        Key::Right => E::RightArrow,
        Key::Up => E::UpArrow,
        Key::Down => E::DownArrow,
        Key::Home => E::Home,
        Key::End => E::End,
        Key::PageUp => E::PageUp,
        Key::PageDown => E::PageDown,
        Key::Shift => E::Shift,
        Key::Control => E::Control,
        Key::Alt => E::Alt,
        Key::Meta => E::Meta,
        Key::Space => E::Space,
        #[cfg(not(target_os = "macos"))]
        Key::Insert => E::Insert,
        // Extended Apple keyboards expose this position as Help.
        #[cfg(target_os = "macos")]
        Key::Insert => E::Help,
        Key::F1 => E::F1,
        Key::F2 => E::F2,
        Key::F3 => E::F3,
        Key::F4 => E::F4,
        Key::F5 => E::F5,
        Key::F6 => E::F6,
        Key::F7 => E::F7,
        Key::F8 => E::F8,
        Key::F9 => E::F9,
        Key::F10 => E::F10,
        Key::F11 => E::F11,
        Key::F12 => E::F12,
        // Windows accelerators match virtual keys. A Unicode keystroke
        // may fall back to typing a character instead of triggering Paste.
        #[cfg(windows)]
        Key::Letter(c) if c.is_ascii_alphanumeric() => E::Other(c.to_ascii_uppercase() as u32),
        Key::Letter(c) => E::Unicode(c),
        #[cfg(windows)]
        Key::Symbol(c) => match c {
            ';' => E::Other(0xba),
            '=' => E::Other(0xbb),
            ',' => E::Other(0xbc),
            '-' => E::Other(0xbd),
            '.' => E::Other(0xbe),
            '/' => E::Other(0xbf),
            '`' => E::Other(0xc0),
            '[' => E::Other(0xdb),
            '\\' => E::Other(0xdc),
            ']' => E::Other(0xdd),
            '\'' => E::Other(0xde),
            _ => E::Unicode(c),
        },
        #[cfg(not(windows))]
        Key::Symbol(c) => E::Unicode(c),
    }
}

#[cfg(target_os = "macos")]
mod permissions {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }
    pub fn screen() -> bool {
        // These OS queries have no pointer arguments or caller preconditions.
        unsafe { CGPreflightScreenCaptureAccess() }
    }
    pub fn request() {
        unsafe {
            CGRequestScreenCaptureAccess();
        }
    }
    pub fn input() -> bool {
        unsafe { AXIsProcessTrusted() }
    }
}
pub fn screen_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        permissions::screen()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}
pub fn input_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        permissions::input()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}
pub fn request_screen_permission() {
    #[cfg(target_os = "macos")]
    permissions::request();
}
pub fn open_input_settings() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .spawn()?;
    }
    Ok(())
}

/// Open the operating system's date and time settings.
///
/// OraxDesk cannot change the clock itself: doing that needs administrator
/// rights, and silently changing a person's clock is worse than asking them
/// to do it. The registry rejects signed requests more than two minutes out,
/// and an invitation looks expired to a helper when the host's clock is off,
/// so the one useful action is to put the settings page in front of them.
pub fn open_time_settings() -> Result<()> {
    #[cfg(windows)]
    {
        // `start` is a cmd built-in; explorer.exe returns a failure code even
        // when it opens the page, so cmd is the reliable form.
        std::process::Command::new("cmd")
            .args(["/C", "start", "", "ms-settings:dateandtime"])
            .spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.datetime")
            .spawn()?;
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("gnome-control-center")
            .arg("datetime")
            .spawn();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_and_directions_map_without_aliasing() {
        assert_eq!(native_button(Button::Left), enigo::Button::Left);
        assert_eq!(native_button(Button::Middle), enigo::Button::Middle);
        assert_eq!(native_button(Button::Right), enigo::Button::Right);
        assert_eq!(direction(true), Direction::Press);
        assert_eq!(direction(false), Direction::Release);
    }

    #[test]
    fn keys_keep_special_keys_and_unicode_distinct() {
        assert_eq!(native_key(Key::Enter), enigo::Key::Return);
        assert_eq!(native_key(Key::Space), enigo::Key::Space);
        assert_eq!(native_key(Key::Letter('ع')), enigo::Key::Unicode('ع'));
        #[cfg(windows)]
        {
            assert_eq!(native_key(Key::Letter('v')), enigo::Key::Other(0x56));
            assert_eq!(native_key(Key::Letter('3')), enigo::Key::Other(0x33));
        }
        #[cfg(not(windows))]
        assert_eq!(native_key(Key::Letter('A')), enigo::Key::Unicode('A'));
    }
}
