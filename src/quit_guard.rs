//! Asks before quitting with unsaved edits, on macOS.
//!
//! `⌘Q`, Quit in the Dock and logging out end the app directly, without a close
//! request for the window, so egui never gets a chance to ask. macOS does offer
//! the app delegate a say through `applicationShouldTerminate:`, but winit's
//! delegate does not implement it. We add that one method to it.

use eframe::egui;

#[cfg(target_os = "macos")]
mod imp {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;

    use eframe::egui;
    use objc2::encode::{Encode, Encoding, RefEncode};
    use objc2::runtime::{AnyObject, Imp, Sel};
    use objc2::{ffi, sel};
    use objc2_app_kit::NSApplication;
    use objc2_foundation::MainThreadMarker;

    static UNSAVED: AtomicBool = AtomicBool::new(false);
    static QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);
    static CONTEXT: OnceLock<egui::Context> = OnceLock::new();

    // Values of `NSApplicationTerminateReply`.
    const TERMINATE_CANCEL: usize = 0;
    const TERMINATE_NOW: usize = 1;

    extern "C" fn should_terminate(_: *mut AnyObject, _: Sel, _: *mut AnyObject) -> usize {
        if !UNSAVED.load(Ordering::SeqCst) {
            return TERMINATE_NOW;
        }
        QUIT_REQUESTED.store(true, Ordering::SeqCst);
        if let Some(ctx) = CONTEXT.get() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
        }
        TERMINATE_CANCEL
    }

    pub fn install(ctx: &egui::Context) {
        if CONTEXT.set(ctx.clone()).is_err() {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: called on the main thread; the delegate is only borrowed.
        let Some(delegate) = (unsafe { app.delegate() }) else {
            return;
        };

        let selector = sel!(applicationShouldTerminate:);
        let types = format!(
            "{}{}{}{}\0",
            usize::ENCODING,
            <AnyObject as RefEncode>::ENCODING_REF,
            Encoding::Sel,
            <AnyObject as RefEncode>::ENCODING_REF,
        );
        let method: extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize = should_terminate;
        // SAFETY: the function matches the selector's signature and the type
        // string. `class_addMethod` never replaces an existing method, so if
        // winit gains its own implementation, this does nothing.
        unsafe {
            let object = objc2::rc::Retained::as_ptr(&delegate).cast::<ffi::objc_object>();
            let class = ffi::object_getClass(object).cast_mut();
            let method: Imp = std::mem::transmute(method);
            ffi::class_addMethod(
                class,
                selector.as_ptr(),
                Some(method),
                types.as_ptr().cast(),
            );
        }
        // AppKit remembers which methods the delegate has; make it look again.
        app.setDelegate(None);
        app.setDelegate(Some(&delegate));
    }

    pub fn set_unsaved(unsaved: bool) {
        UNSAVED.store(unsaved, Ordering::SeqCst);
    }

    pub fn take_quit_request() -> bool {
        QUIT_REQUESTED.swap(false, Ordering::SeqCst)
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn install(_: &eframe::egui::Context) {}
    pub fn set_unsaved(_: bool) {}
    pub fn take_quit_request() -> bool {
        false
    }
}

/// Call once, after the window exists.
pub fn install(ctx: &egui::Context) {
    imp::install(ctx);
}

/// Tells the system whether quitting right now would lose edits.
pub fn set_unsaved(unsaved: bool) {
    imp::set_unsaved(unsaved);
}

/// True once after the system wanted to quit and was told to wait.
pub fn take_quit_request() -> bool {
    imp::take_quit_request()
}
