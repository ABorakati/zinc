//! A window that closes on a Mac. AppKit watches the views of a window with key-value observing,
//! which swaps the class of a view, and so does AccessKit. If AccessKit puts the old class back while
//! AppKit still watches, AppKit aborts the app as it removes its observer.
//!
//! AccessKit runs only on the main thread, so this program has its own `main` instead of `#[test]`.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    if !cfg!(target_os = "macos") || has("--ignored") {
        return;
    }
    // How cargo-nextest asks for the names of the tests.
    if has("--list") {
        println!("a_view_can_be_unobserved_after_accesskit_has_left_it: test");
        return;
    }
    #[cfg(target_os = "macos")]
    mac::a_view_can_be_unobserved_after_accesskit_has_left_it();
}

#[cfg(target_os = "macos")]
mod mac {
    use accesskit::{ActionHandler, ActionRequest, ActivationHandler, TreeUpdate};
    use accesskit_macos::SubclassingAdapter;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;

    struct Nothing;

    impl ActivationHandler for Nothing {
        fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
            None
        }
    }

    impl ActionHandler for Nothing {
        fn do_action(&mut self, _request: ActionRequest) {}
    }

    pub fn a_view_can_be_unobserved_after_accesskit_has_left_it() {
        // SAFETY: plain objects that only this test uses. The view is in no window.
        unsafe {
            let view: Retained<AnyObject> = msg_send![class!(NSView), new];
            let observer: Retained<AnyObject> = msg_send![class!(NSObject), new];
            // The property named in the crash reports.
            let property = NSString::from_str("nextResponder");
            let adapter =
                SubclassingAdapter::new(Retained::as_ptr(&view) as *mut _, Nothing, Nothing);
            let _: () = msg_send![
                &*view,
                addObserver: &*observer,
                forKeyPath: &*property,
                options: 0_usize,
                context: std::ptr::null_mut::<std::ffi::c_void>()
            ];
            drop(adapter);

            // The class without the helper must still answer.
            let _: *mut AnyObject = msg_send![&*view, accessibilityChildren];
            let removed = objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
                let _: () = msg_send![&*view, removeObserver: &*observer, forKeyPath: &*property];
            }));
            assert!(removed.is_ok(), "{removed:?}");
        }
    }
}
