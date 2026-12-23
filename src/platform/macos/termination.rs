//! Quitting through AppKit: when the user logs out or another app asks Quill
//! to quit, AppKit ends the process without returning from the event loop.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{class, define_class, msg_send, sel, AnyThread, DefinedClass};
use objc2_app_kit::NSApplicationWillTerminateNotification;
use objc2_foundation::NSString;

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "QuillTerminationObserver"]
    #[ivars = fn()]
    struct Observer;

    unsafe impl NSObjectProtocol for Observer {}

    impl Observer {
        #[unsafe(method(willTerminate:))]
        fn will_terminate(&self, _notification: &AnyObject) {
            self.ivars()();
        }
    }
);

/// Call `handler` on the main thread before AppKit ends the process.
pub fn before_termination(handler: fn()) {
    // SAFETY: a constant string exported by AppKit.
    observe(unsafe { NSApplicationWillTerminateNotification }, handler);
}

/// Call `handler` for every `notification` of this process.
pub(super) fn observe(notification: &NSString, handler: fn()) {
    let observer = Observer::alloc().set_ivars(handler);
    // SAFETY: `init` of NSObject; the selector exists above and takes the
    // notification; no particular sender is asked for.
    unsafe {
        let observer: Retained<Observer> = msg_send![super(observer), init];
        let center: Retained<AnyObject> = msg_send![class!(NSNotificationCenter), defaultCenter];
        let () = msg_send![
            &*center,
            addObserver: &*observer,
            selector: sel!(willTerminate:),
            name: notification,
            object: None::<&AnyObject>,
        ];
        // The center does not keep it alive, and it is needed to the end.
        std::mem::forget(observer);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    /// Not with the real notification: AppKit listens to it as well, and
    /// waits for the main thread, which a test does not have.
    #[test]
    fn the_handler_runs_for_every_notification() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        let name = NSString::from_str("QuillTestNotification");
        observe(&name, || {
            CALLS.fetch_add(1, Ordering::SeqCst);
        });
        for calls in 1..=2 {
            // SAFETY: posts a notification of this name without a sender.
            unsafe {
                let center: Retained<AnyObject> =
                    msg_send![class!(NSNotificationCenter), defaultCenter];
                let () =
                    msg_send![&*center, postNotificationName: &*name, object: None::<&AnyObject>];
            }
            assert_eq!(CALLS.load(Ordering::SeqCst), calls);
        }
    }
}
