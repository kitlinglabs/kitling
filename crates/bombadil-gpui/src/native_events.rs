//! The platform's own event queue, which a driven session otherwise never runs: the app's tasks
//! run on GPUI's test dispatcher, but the native window still queues its own work there.

/// Runs what the platform has queued for the main thread, waiting briefly for more.
#[cfg(target_os = "macos")]
pub fn run_queued() {
    use core_foundation::base::TCFType as _;
    use core_foundation::runloop::CFRunLoop;
    use core_foundation::string::CFString;
    use std::time::Duration;

    let mode = CFString::from_static_string("kCFRunLoopDefaultMode");
    CFRunLoop::run_in_mode(mode.as_concrete_TypeRef(), Duration::from_millis(5), true);
}

#[cfg(not(target_os = "macos"))]
pub fn run_queued() {}
