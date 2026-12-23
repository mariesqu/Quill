//! How Quill was started, and that it was opened again.
//!
//! Opening an app that runs already starts no second copy: macOS sends the
//! first one the Apple event "reopen". Usually the application's delegate
//! answers it (`applicationShouldHandleReopen`), but that delegate is winit's,
//! which panics if it is replaced. AppKit only calls the delegate from its own
//! handler for that event, so Quill registers a handler for the event instead,
//! with the public API for it (`NSAppleEventManager`). There is one handler per
//! event, so this takes the place of AppKit's. That one would only have asked
//! the delegate, which does not answer, and brought back a minimized window,
//! which Quill does itself. winit does not use Apple events at all.

use std::sync::atomic::{AtomicBool, Ordering};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{class, define_class, msg_send, sel, AnyThread, DefinedClass};
use objc2_app_kit::NSApplicationDidFinishLaunchingNotification;

use super::termination::observe;

/// The constants of `AERegistry.h` and `AppleEvents.h`.
const CORE_EVENTS: u32 = u32::from_be_bytes(*b"aevt");
const OPEN: u32 = u32::from_be_bytes(*b"oapp");
const REOPEN: u32 = u32::from_be_bytes(*b"rapp");
const LAUNCH_DATA: u32 = u32::from_be_bytes(*b"prdt");
const AS_LOGIN_ITEM: u32 = u32::from_be_bytes(*b"lgit");

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "QuillReopenHandler"]
    #[ivars = Box<dyn Fn()>]
    struct Handler;

    unsafe impl NSObjectProtocol for Handler {}

    impl Handler {
        #[unsafe(method(reopened:reply:))]
        fn reopened(&self, _event: &AnyObject, _reply: &AnyObject) {
            self.ivars()();
        }
    }
);

fn events() -> Retained<AnyObject> {
    // SAFETY: returns the one manager of the process.
    unsafe { msg_send![class!(NSAppleEventManager), sharedAppleEventManager] }
}

/// Call `handler` on the main thread when the user opens Quill while it runs.
/// Call this once the event loop runs: AppKit registers its own handlers when
/// the app starts.
pub fn on_reopen(handler: Box<dyn Fn()>) {
    let handler = Handler::alloc().set_ivars(handler);
    // SAFETY: `init` of NSObject; the selector exists above and takes the event
    // and the reply.
    unsafe {
        let handler: Retained<Handler> = msg_send![super(handler), init];
        let () = msg_send![
            &*events(),
            setEventHandler: &*handler,
            andSelector: sel!(reopened:reply:),
            forEventClass: CORE_EVENTS,
            andEventID: REOPEN,
        ];
        // The manager does not keep it alive, and it is needed to the end.
        std::mem::forget(handler);
    }
}

static AT_LOGIN: AtomicBool = AtomicBool::new(false);

/// Note how Quill is being started. Call it before the event loop exists: the
/// event that says so is only there while AppKit finishes launching.
pub fn watch_start() {
    // SAFETY: a constant string exported by AppKit.
    let launched = unsafe { NSApplicationDidFinishLaunchingNotification };
    observe(launched, || {
        started_at_login();
    });
}

/// Whether macOS has started Quill as a login item. Call it once the event loop
/// runs.
pub fn started_at_login() -> bool {
    // The first turn of the event loop is still part of the launch, and may
    // come before the notification.
    // SAFETY: returns the event that is being handled, or nil.
    let event: Option<Retained<AnyObject>> = unsafe { msg_send![&*events(), currentAppleEvent] };
    if event.is_some_and(|event| is_login(&event)) {
        AT_LOGIN.store(true, Ordering::Release);
    }
    AT_LOGIN.load(Ordering::Acquire)
}

/// `event` is an `NSAppleEventDescriptor`.
fn is_login(event: &AnyObject) -> bool {
    // SAFETY: the methods return what is declared here.
    unsafe {
        let id: u32 = msg_send![event, eventID];
        let data: Option<Retained<AnyObject>> =
            msg_send![event, paramDescriptorForKeyword: LAUNCH_DATA];
        id == OPEN
            && data.is_some_and(|data| {
                let code: u32 = msg_send![&*data, enumCodeValue];
                code == AS_LOGIN_ITEM
            })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use objc2::encode::{Encoding, RefEncode};

    use super::*;

    /// The C struct inside a descriptor.
    #[repr(C)]
    struct AEDesc([u8; 0]);

    // SAFETY: the encoding of the struct in `AEDataModel.h`.
    unsafe impl RefEncode for AEDesc {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct(
            "AEDesc",
            &[
                Encoding::UInt,
                Encoding::Pointer(&Encoding::Pointer(&Encoding::Struct(
                    "OpaqueAEDataStorageType",
                    &[],
                ))),
            ],
        ));
    }

    fn event(id: u32, launch_data: Option<u32>) -> Retained<AnyObject> {
        // SAFETY: the methods take and return what is declared here.
        unsafe {
            let descriptor = class!(NSAppleEventDescriptor);
            let event: Retained<AnyObject> = msg_send![
                descriptor,
                appleEventWithEventClass: CORE_EVENTS,
                eventID: id,
                targetDescriptor: None::<&AnyObject>,
                returnID: -1i16,
                transactionID: 0i32,
            ];
            if let Some(code) = launch_data {
                let data: Retained<AnyObject> = msg_send![descriptor, descriptorWithEnumCode: code];
                let () = msg_send![&*event, setParamDescriptor: &*data, forKeyword: LAUNCH_DATA];
            }
            event
        }
    }

    #[test]
    fn a_login_item_is_told_apart_from_a_start_by_hand() {
        assert!(is_login(&event(OPEN, Some(AS_LOGIN_ITEM))));
        assert!(!is_login(&event(OPEN, None)));
        let service = u32::from_be_bytes(*b"svit");
        assert!(!is_login(&event(OPEN, Some(service))));
        assert!(!is_login(&event(REOPEN, Some(AS_LOGIN_ITEM))));
        assert!(!started_at_login(), "no event is being handled");
    }

    /// Hands the event to the manager as macOS does, within this process.
    #[test]
    fn opening_quill_again_calls_the_handler() {
        let calls = Rc::new(Cell::new(0));
        let count = calls.clone();
        on_reopen(Box::new(move || count.set(count.get() + 1)));
        for expected in 1..=2 {
            let (event, reply) = (event(REOPEN, None), event(OPEN, None));
            // SAFETY: both descriptors are Apple events and outlive the call.
            let status: i16 = unsafe {
                let event: *const AEDesc = msg_send![&*event, aeDesc];
                let reply: *const AEDesc = msg_send![&*reply, aeDesc];
                msg_send![
                    &*events(),
                    dispatchRawAppleEvent: event,
                    withRawReply: reply,
                    handlerRefCon: std::ptr::null_mut::<std::ffi::c_void>(),
                ]
            };
            assert_eq!((status, calls.get()), (0, expected));
        }
    }
}
