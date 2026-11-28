//! macOS: the `swiftcloud://oauth/callback?…` link of the browser sign-in, delivered to the
//! running window.
//!
//! The OS routes a registered URL scheme to the app as an Apple event (`GURL`/`GURL`, the
//! URL in the direct-object parameter), to the already running instance when there is one
//! (`packaging/macos/Info.plist` declares the scheme; the Mac app's `Config/Info.plist`
//! declares the same, so only one of the two apps should be the registered handler at a
//! time). winit has no hook for it, so this registers an `NSAppleEventManager` handler
//! before the event loop starts: an event that launched the app is delivered as soon as the
//! loop runs. Every URL is handed to the callback, which (main.rs) keeps only the broker's
//! hand-over (`signin::is_callback`) and passes it to `handle_callback`, which checks the
//! `state` against the sign-in in progress. Nothing logs a URL: it carries a one-time code.
//!
//! Only objc2 + objc2-foundation (the Apple-event keywords are four-character codes written
//! out below, so no `objc2-core-services` is needed), and no Slint: the module can be
//! type-checked on its own.

use std::sync::Mutex;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{class, define_class, msg_send, sel, AnyThread};
use objc2_foundation::NSAppleEventDescriptor;

/// `kInternetEventClass` and `kAEGetURL`: both 'GURL'.
const INTERNET_EVENT_CLASS: u32 = u32::from_be_bytes(*b"GURL");
const AE_GET_URL: u32 = u32::from_be_bytes(*b"GURL");
/// `keyDirectObject`: '----'.
const KEY_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

type Callback = Box<dyn Fn(String) + Send>;

static CALLBACK: Mutex<Option<Callback>> = Mutex::new(None);

define_class!(
    // SAFETY: NSObject has no subclassing requirements and the class has no Drop.
    #[unsafe(super(NSObject))]
    #[name = "UBCUrlHandler"]
    #[ivars = ()]
    struct UrlHandler;

    impl UrlHandler {
        #[unsafe(method(handleGetURL:withReplyEvent:))]
        fn handle_get_url(&self, event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
            // SAFETY: a documented NSAppleEventDescriptor method; the keyword is a FourCharCode.
            let param: Option<Retained<NSAppleEventDescriptor>> =
                unsafe { msg_send![event, paramDescriptorForKeyword: KEY_DIRECT_OBJECT] };
            let url = param.and_then(|d| d.stringValue()).map(|s| s.to_string());
            if let (Some(url), Ok(guard)) = (url, CALLBACK.lock()) {
                if let Some(callback) = guard.as_ref() {
                    callback(url);
                }
            }
        }
    }
);

/// Start delivering the browser's hand-over to `on_url` (any thread is fine for the
/// callback; it is called on the main thread). Call once, on the main thread, before the
/// event loop runs. False when it was already installed.
pub fn install(on_url: impl Fn(String) + Send + 'static) -> bool {
    {
        let Ok(mut slot) = CALLBACK.lock() else { return false };
        if slot.is_some() {
            return false;
        }
        *slot = Some(Box::new(on_url));
    }
    let handler: Retained<UrlHandler> = {
        let this = UrlHandler::alloc().set_ivars(());
        // SAFETY: plain NSObject init on a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    };
    // SAFETY: NSAppleEventManager's documented API; `handler` implements the selector with
    // the signature it expects. The manager doesn't retain its handler, so this one lives for
    // the rest of the process (it is installed once).
    unsafe {
        let manager: Retained<AnyObject> = msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
        let _: () = msg_send![
            &*manager,
            setEventHandler: &*handler,
            andSelector: sel!(handleGetURL:withReplyEvent:),
            forEventClass: INTERNET_EVENT_CLASS,
            andEventID: AE_GET_URL
        ];
    }
    std::mem::forget(handler);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_character_codes_are_apples() {
        assert_eq!(INTERNET_EVENT_CLASS, 0x4755_524C);
        assert_eq!(KEY_DIRECT_OBJECT, 0x2D2D_2D2D);
    }
}
