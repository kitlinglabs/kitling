//! The runner's platform: the real macOS platform for windows, displays, text, cursor, and
//! keyboard, with every effect on the rest of the machine made inert.
//!
//! `VisualTestPlatform` fakes the clipboard, prompts, credentials, and app lifecycle itself, but
//! hands `open_url`, `reveal_path`, and `open_with_system` to the platform it wraps. Those run
//! whenever a scenario clicks a link (gpui-component's text views and links call
//! `App::open_url` themselves) or "Show in Finder", and would open the browser or Finder on the
//! person's desktop. Wrapped in [`SandboxedPlatform`], they do nothing. Every other effectful
//! method is inert too, so a later `VisualTestPlatform` that forwards more still reaches nothing.

use gpui::{
    ActivityGuard, AnyWindowHandle, BackgroundExecutor, ClipboardItem, CursorStyle,
    ForegroundExecutor, Keymap, Menu, MenuItem, PathPromptOptions, Platform, PlatformDisplay,
    PlatformKeyboardLayout, PlatformKeyboardMapper, PlatformTextSystem, PlatformWindow, Task,
    ThermalState, WindowAppearance, WindowParams,
};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

/// Forwards rendering, input, and display queries to `inner`; does nothing else.
pub struct SandboxedPlatform {
    inner: Rc<dyn Platform>,
}

impl SandboxedPlatform {
    pub fn new(inner: Rc<dyn Platform>) -> Self {
        Self { inner }
    }
}

/// Logs an effect the sandbox did not perform.
fn refused(effect: &str) {
    tracing::info!("verify sandbox: not {effect}");
}

/// A prompt the person dismissed: the sandbox shows no system panel.
fn dismissed<T>() -> futures::channel::oneshot::Receiver<anyhow::Result<Option<T>>> {
    let (sender, receiver) = futures::channel::oneshot::channel();
    let _ = sender.send(Ok(None));
    receiver
}

impl Platform for SandboxedPlatform {
    fn platform_info(&self) -> gpui::PlatformInfo {
        self.inner.platform_info()
    }

    fn background_executor(&self) -> BackgroundExecutor {
        self.inner.background_executor()
    }

    fn foreground_executor(&self) -> ForegroundExecutor {
        self.inner.foreground_executor()
    }

    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.inner.text_system()
    }

    fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>) {
        self.inner.run(on_finish_launching);
    }

    fn quit(&self) {}

    fn restart(&self, _binary_path: Option<PathBuf>, _arguments: Vec<OsString>) {
        refused("restarting the app");
    }

    fn activate(&self, _ignoring_other_apps: bool) {}

    fn hide(&self) {}

    fn hide_other_apps(&self) {}

    fn unhide_other_apps(&self) {}

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        self.inner.displays()
    }

    fn on_displays_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_displays_changed(callback);
    }

    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        self.inner.primary_display()
    }

    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.inner.active_window()
    }

    fn window_stack(&self) -> Option<Vec<AnyWindowHandle>> {
        self.inner.window_stack()
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        options: WindowParams,
    ) -> anyhow::Result<Box<dyn PlatformWindow>> {
        self.inner.open_window(handle, options)
    }

    fn window_appearance(&self) -> WindowAppearance {
        self.inner.window_appearance()
    }

    fn open_url(&self, _url: &str) {
        refused("opening a URL");
    }

    fn on_open_urls(&self, _callback: Box<dyn FnMut(Vec<String>)>) {}

    fn register_url_scheme(&self, _url: &str) -> Task<anyhow::Result<()>> {
        refused("registering a URL scheme");
        Task::ready(Ok(()))
    }

    fn prompt_for_paths(
        &self,
        _options: PathPromptOptions,
    ) -> futures::channel::oneshot::Receiver<anyhow::Result<Option<Vec<PathBuf>>>> {
        refused("showing an open panel");
        dismissed()
    }

    fn prompt_for_new_path(
        &self,
        _directory: &Path,
        _suggested_name: Option<&str>,
    ) -> futures::channel::oneshot::Receiver<anyhow::Result<Option<PathBuf>>> {
        refused("showing a save panel");
        dismissed()
    }

    fn can_select_mixed_files_and_dirs(&self) -> bool {
        true
    }

    fn reveal_path(&self, _path: &Path) {
        refused("revealing a file in Finder");
    }

    fn open_with_system(&self, _path: &Path) {
        refused("opening a file with its default app");
    }

    fn on_quit(&self, _callback: Box<dyn FnMut() -> bool>) {}

    fn on_reopen(&self, _callback: Box<dyn FnMut()>) {}

    fn on_system_sleep(&self, _callback: Box<dyn FnMut()>) {}

    fn on_system_wake(&self, _callback: Box<dyn FnMut()>) {}

    fn set_menus(&self, _menus: Vec<Menu>, _keymap: &Keymap) {}

    fn set_dock_menu(&self, _menu: Vec<MenuItem>, _keymap: &Keymap) {}

    fn on_app_menu_action(&self, _callback: Box<dyn FnMut(&dyn gpui::Action)>) {}

    fn on_will_open_app_menu(&self, _callback: Box<dyn FnMut()>) {}

    fn on_validate_app_menu_command(&self, _callback: Box<dyn FnMut(&dyn gpui::Action) -> bool>) {}

    fn thermal_state(&self) -> ThermalState {
        ThermalState::Nominal
    }

    fn on_thermal_state_change(&self, _callback: Box<dyn FnMut()>) {}

    fn prevent_idle_sleep(&self, _reason: &str) -> Task<anyhow::Result<ActivityGuard>> {
        Task::ready(Err(anyhow::anyhow!(
            "idle sleep is not prevented in the verify sandbox"
        )))
    }

    fn app_path(&self) -> anyhow::Result<PathBuf> {
        self.inner.app_path()
    }

    fn path_for_auxiliary_executable(&self, name: &str) -> anyhow::Result<PathBuf> {
        self.inner.path_for_auxiliary_executable(name)
    }

    fn set_cursor_style(&self, style: CursorStyle) {
        self.inner.set_cursor_style(style);
    }

    fn hide_cursor_until_mouse_moves(&self) {
        self.inner.hide_cursor_until_mouse_moves();
    }

    fn is_cursor_visible(&self) -> bool {
        self.inner.is_cursor_visible()
    }

    fn should_auto_hide_scrollbars(&self) -> bool {
        self.inner.should_auto_hide_scrollbars()
    }

    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        None
    }

    fn write_to_clipboard(&self, _item: ClipboardItem) {
        refused("writing the clipboard");
    }

    #[cfg(target_os = "macos")]
    fn read_from_find_pasteboard(&self) -> Option<ClipboardItem> {
        None
    }

    #[cfg(target_os = "macos")]
    fn write_to_find_pasteboard(&self, _item: ClipboardItem) {
        refused("writing the find pasteboard");
    }

    fn write_credentials(
        &self,
        _url: &str,
        _username: &str,
        _password: &[u8],
    ) -> Task<anyhow::Result<()>> {
        refused("writing the Keychain");
        Task::ready(Ok(()))
    }

    fn read_credentials(&self, _url: &str) -> Task<anyhow::Result<Option<(String, Vec<u8>)>>> {
        Task::ready(Ok(None))
    }

    fn delete_credentials(&self, _url: &str) -> Task<anyhow::Result<()>> {
        refused("deleting from the Keychain");
        Task::ready(Ok(()))
    }

    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        self.inner.keyboard_layout()
    }

    fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
        self.inner.keyboard_mapper()
    }

    fn on_keyboard_layout_change(&self, _callback: Box<dyn FnMut()>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A platform that fails the test when anything reaches it.
    struct Untouchable;

    macro_rules! untouched {
        () => {
            panic!("the sandbox forwarded a host effect to the real platform")
        };
    }

    impl Platform for Untouchable {
        // Asked while the app starts, not a host effect.
        fn platform_info(&self) -> gpui::PlatformInfo {
            gpui::PlatformInfo {
                os: gpui::OperatingSystem::Mac,
                target: gpui::PlatformTarget::Native,
            }
        }

        fn on_displays_changed(&self, _: Box<dyn FnMut()>) {}

        fn background_executor(&self) -> BackgroundExecutor {
            untouched!()
        }
        fn foreground_executor(&self) -> ForegroundExecutor {
            untouched!()
        }
        fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
            untouched!()
        }
        fn run(&self, _: Box<dyn 'static + FnOnce()>) {
            untouched!()
        }
        fn quit(&self) {
            untouched!()
        }
        fn restart(&self, _: Option<PathBuf>, _: Vec<OsString>) {
            untouched!()
        }
        fn activate(&self, _: bool) {
            untouched!()
        }
        fn hide(&self) {
            untouched!()
        }
        fn hide_other_apps(&self) {
            untouched!()
        }
        fn unhide_other_apps(&self) {
            untouched!()
        }
        fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
            untouched!()
        }
        fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
            untouched!()
        }
        fn active_window(&self) -> Option<AnyWindowHandle> {
            untouched!()
        }
        fn open_window(
            &self,
            _: AnyWindowHandle,
            _: WindowParams,
        ) -> anyhow::Result<Box<dyn PlatformWindow>> {
            untouched!()
        }
        fn window_appearance(&self) -> WindowAppearance {
            untouched!()
        }
        fn open_url(&self, _: &str) {
            untouched!()
        }
        fn on_open_urls(&self, _: Box<dyn FnMut(Vec<String>)>) {
            untouched!()
        }
        fn register_url_scheme(&self, _: &str) -> Task<anyhow::Result<()>> {
            untouched!()
        }
        fn prompt_for_paths(
            &self,
            _: PathPromptOptions,
        ) -> futures::channel::oneshot::Receiver<anyhow::Result<Option<Vec<PathBuf>>>> {
            untouched!()
        }
        fn prompt_for_new_path(
            &self,
            _: &Path,
            _: Option<&str>,
        ) -> futures::channel::oneshot::Receiver<anyhow::Result<Option<PathBuf>>> {
            untouched!()
        }
        fn can_select_mixed_files_and_dirs(&self) -> bool {
            untouched!()
        }
        fn reveal_path(&self, _: &Path) {
            untouched!()
        }
        fn open_with_system(&self, _: &Path) {
            untouched!()
        }
        fn on_quit(&self, _: Box<dyn FnMut() -> bool>) {
            untouched!()
        }
        fn on_reopen(&self, _: Box<dyn FnMut()>) {
            untouched!()
        }
        fn on_system_sleep(&self, _: Box<dyn FnMut()>) {
            untouched!()
        }
        fn on_system_wake(&self, _: Box<dyn FnMut()>) {
            untouched!()
        }
        fn set_menus(&self, _: Vec<Menu>, _: &Keymap) {
            untouched!()
        }
        fn set_dock_menu(&self, _: Vec<MenuItem>, _: &Keymap) {
            untouched!()
        }
        fn on_app_menu_action(&self, _: Box<dyn FnMut(&dyn gpui::Action)>) {
            untouched!()
        }
        fn on_will_open_app_menu(&self, _: Box<dyn FnMut()>) {
            untouched!()
        }
        fn on_validate_app_menu_command(&self, _: Box<dyn FnMut(&dyn gpui::Action) -> bool>) {
            untouched!()
        }
        fn thermal_state(&self) -> ThermalState {
            untouched!()
        }
        fn on_thermal_state_change(&self, _: Box<dyn FnMut()>) {
            untouched!()
        }
        fn prevent_idle_sleep(&self, _: &str) -> Task<anyhow::Result<ActivityGuard>> {
            untouched!()
        }
        fn app_path(&self) -> anyhow::Result<PathBuf> {
            untouched!()
        }
        fn path_for_auxiliary_executable(&self, _: &str) -> anyhow::Result<PathBuf> {
            untouched!()
        }
        fn set_cursor_style(&self, _: CursorStyle) {
            untouched!()
        }
        fn hide_cursor_until_mouse_moves(&self) {
            untouched!()
        }
        fn is_cursor_visible(&self) -> bool {
            untouched!()
        }
        fn should_auto_hide_scrollbars(&self) -> bool {
            untouched!()
        }
        fn read_from_clipboard(&self) -> Option<ClipboardItem> {
            untouched!()
        }
        fn write_to_clipboard(&self, _: ClipboardItem) {
            untouched!()
        }
        #[cfg(target_os = "macos")]
        fn read_from_find_pasteboard(&self) -> Option<ClipboardItem> {
            untouched!()
        }
        #[cfg(target_os = "macos")]
        fn write_to_find_pasteboard(&self, _: ClipboardItem) {
            untouched!()
        }
        fn write_credentials(&self, _: &str, _: &str, _: &[u8]) -> Task<anyhow::Result<()>> {
            untouched!()
        }
        fn read_credentials(&self, _: &str) -> Task<anyhow::Result<Option<(String, Vec<u8>)>>> {
            untouched!()
        }
        fn delete_credentials(&self, _: &str) -> Task<anyhow::Result<()>> {
            untouched!()
        }
        fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
            untouched!()
        }
        fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
            untouched!()
        }
        fn on_keyboard_layout_change(&self, _: Box<dyn FnMut()>) {
            untouched!()
        }
    }

    #[test]
    fn effects_on_the_machine_never_reach_the_real_platform() {
        let platform = SandboxedPlatform::new(Rc::new(Untouchable));
        platform.open_url("https://example.com");
        platform.reveal_path(Path::new("/"));
        platform.open_with_system(Path::new("/"));
        platform.restart(None, Vec::new());
        platform.quit();
        platform.write_to_clipboard(ClipboardItem::new_string("secret".to_owned()));
        assert_eq!(platform.read_from_clipboard(), None);
        drop(platform.write_credentials("https://example.com", "user", b"secret"));
        drop(platform.delete_credentials("https://example.com"));
        drop(platform.register_url_scheme("app"));
        drop(platform.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: None,
        }));
        drop(platform.prompt_for_new_path(Path::new("/"), None));
    }
}
