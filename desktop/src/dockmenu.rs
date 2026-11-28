//! macOS Dock menu: transport + Like for the current track (right-click the Dock icon), the
//! Mac app's `AppDelegate.applicationDockMenu`. What the menu holds is `nowinfo::dock_items`;
//! this file builds the NSMenu and routes the clicks.
//!
//! Slint's winit backend owns the NSApplication delegate (winit's own class), so there is no
//! delegate of ours to implement `applicationDockMenu:`. The method is added to the existing
//! delegate class at runtime instead (`class_addMethod`); AppKit asks for the menu each time
//! the Dock icon is right-clicked, which is why it is built from the last published state.
//! The delegate exists once the event loop has been created, so `install` is tried on every
//! publish until it succeeds.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Imp, NSObject, Sel};
use objc2::{define_class, ffi, msg_send, sel, AnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSImage, NSMenu, NSMenuItem};
use objc2_foundation::NSString;

use crate::macos_media;
use crate::media::MediaCommand;
use crate::nowinfo::{self, DockAction, DockItem};

thread_local! {
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
    static TARGET: RefCell<Option<Retained<Target>>> = const { RefCell::new(None) };
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and the class has no Drop.
    #[unsafe(super(NSObject))]
    #[name = "UBCDockTarget"]
    #[ivars = ()]
    struct Target;

    impl Target {
        #[unsafe(method(fire:))]
        fn fire(&self, sender: &NSMenuItem) {
            match sender.tag() {
                0 => macos_media::send(MediaCommand::PlayPause),
                1 => macos_media::send(MediaCommand::Next),
                2 => macos_media::send(MediaCommand::Previous),
                _ => macos_media::toggle_like(),
            }
        }
    }
);

fn tag(action: DockAction) -> isize {
    match action {
        DockAction::PlayPause => 0,
        DockAction::Next => 1,
        DockAction::Previous => 2,
        DockAction::Like => 3,
    }
}

/// Adds `applicationDockMenu:` to the application delegate's class. Main thread; a no-op
/// once done, and until the delegate exists.
pub fn install() {
    if INSTALLED.with(Cell::get) {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(delegate) = NSApplication::sharedApplication(mtm).delegate() else { return };
    INSTALLED.with(|i| i.set(true));
    // SAFETY: the delegate is an Objective-C object; its class is only used to add a method
    // with the signature `NSMenu *(id self, SEL, NSApplication *)` that AppKit expects
    // (type encoding "@@:@"). A class that already has the method makes this return NO.
    let added = unsafe {
        let object = &*(Retained::as_ptr(&delegate) as *const AnyObject);
        let class = object.class() as *const _ as *mut _;
        let imp = std::mem::transmute::<
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut NSMenu,
            Imp,
        >(dock_menu);
        ffi::class_addMethod(class, sel!(applicationDockMenu:), imp, c"@@:@".as_ptr()).as_bool()
    };
    if !added {
        swiftcloud_core::diag!("[dock] the application delegate already has a Dock menu; not adding ours");
    }
}

unsafe extern "C-unwind" fn dock_menu(_this: *mut AnyObject, _cmd: Sel, _app: *mut AnyObject) -> *mut NSMenu {
    let Some(mtm) = MainThreadMarker::new() else { return std::ptr::null_mut() };
    let menu = build(mtm);
    Retained::autorelease_return(menu)
}

fn build(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let target = TARGET.with(|t| {
        t.borrow_mut()
            .get_or_insert_with(|| {
                let this = Target::alloc().set_ivars(());
                // SAFETY: plain NSObject init on a freshly allocated instance.
                unsafe { msg_send![super(this), init] }
            })
            .clone()
    });
    let menu = NSMenu::new(mtm);
    let none = NSString::from_str("");
    for item in nowinfo::dock_items(&macos_media::published(), macos_media::liked()) {
        match item {
            DockItem::Separator => menu.addItem(&NSMenuItem::separatorItem(mtm)),
            DockItem::Info(text) => {
                // SAFETY: a documented initialiser; no action.
                let info = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(&text),
                        None,
                        &none,
                    )
                };
                info.setEnabled(false);
                menu.addItem(&info);
            }
            DockItem::Action(title, symbol, action) => {
                // SAFETY: `fire:` is implemented by `Target`, which the thread-local keeps alive
                // (menu items don't retain their target).
                let entry = unsafe {
                    let entry = NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(title),
                        Some(sel!(fire:)),
                        &none,
                    );
                    entry.setTarget(Some(&target));
                    entry
                };
                entry.setTag(tag(action));
                entry.setImage(
                    NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(symbol), None)
                        .as_deref(),
                );
                menu.addItem(&entry);
            }
        }
    }
    menu
}
