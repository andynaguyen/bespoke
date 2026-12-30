use gpui::Window;

pub use imp::{
    hide_window, is_window_visible, ns_view, ns_window, open_panel, panel_options, show_window,
};

pub fn prepare_overlay_window(window: &Window) {
    imp::prepare_overlay_window(window);
}

/// Rounds the main window's frame at `radius::WINDOW`, the radius its glass
/// is drawn with. macOS 26 rounds a window without a toolbar at 16pt and
/// draws its hairline and shadow there, which left a sliver of desktop
/// between the frame and the glass at each corner.
pub fn prepare_main_window(window: &Window) {
    imp::prepare_main_window(window);
}

pub fn reduce_motion() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

pub use imp::{
    CursorScreen, accessibility_granted, app_is_active, launch_as_accessory,
    microphone_authorization, microphone_granted, prevent_key_status_deadlock,
    prevent_panels_from_taking_focus, request_accessibility, request_microphone,
    set_activation_policy_regular, set_app_appearance, set_window_menu_title,
};

pub use imp::capsule;

mod imp {
    use gpui::{
        App, Bounds, Entity, Pixels, Render, Window, WindowBackgroundAppearance, WindowBounds,
        WindowDecorations, WindowHandle, WindowKind, WindowOptions,
    };
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
    use objc2::{MainThreadMarker, class, msg_send, sel};
    use objc2_app_kit::{
        NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication,
        NSApplicationActivationPolicy, NSEvent, NSScreen, NSUserInterfaceItemIdentification,
        NSView, NSWindow, NSWindowButton,
    };
    use objc2_foundation::{NSDictionary, NSNumber, NSPoint, NSRect, NSString};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    /// GPUI's content view. It lives as long as its window, so drop the reference with the window.
    pub fn ns_view(window: &Window) -> Option<&'static NSView> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return None;
        };
        // SAFETY: GPUI hands out its live content view.
        Some(unsafe { handle.ns_view.cast::<NSView>().as_ref() })
    }

    pub fn ns_window(window: &Window) -> Option<Retained<NSWindow>> {
        ns_view(window)?.window()
    }

    /// A transparent panel at `bounds` with no title bar. It opens hidden.
    pub fn panel_options(bounds: Bounds<Pixels>) -> WindowOptions {
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: false,
            show: false,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some(crate::app_handle::APP_IDENTIFIER.into()),
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        }
    }

    /// Opens a window that never takes the keys and has no shadow.
    pub fn open_panel<V: Render>(
        options: WindowOptions,
        view: Entity<V>,
        cx: &mut App,
    ) -> gpui::Result<WindowHandle<V>> {
        cx.open_window(options, move |window, _| {
            prepare_overlay_window(window);
            view
        })
    }

    /// Hides a window without destroying it, so its views keep their state. The native call runs
    /// on the next main-thread turn: AppKit notifies GPUI synchronously when key status changes,
    /// and GPUI cannot handle that while the caller holds the app.
    pub fn hide_window(window: &Window, cx: &App) {
        if let Some(ns_window) = ns_window(window) {
            cx.foreground_executor()
                .spawn(async move { ns_window.orderOut(None) })
                .detach();
        }
    }

    /// Shows a hidden window and gives it focus, on the next main-thread turn.
    pub fn show_window(window: &Window, cx: &gpui::App) {
        let ns_window = ns_window(window);
        cx.foreground_executor()
            .spawn(async move {
                if let Some(ns_window) = ns_window {
                    if ns_window.isMiniaturized() {
                        ns_window.deminiaturize(None);
                    }
                    ns_window.makeKeyAndOrderFront(None);
                }
                if let Some(mtm) = MainThreadMarker::new() {
                    #[allow(deprecated)]
                    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
                }
            })
            .detach();
    }

    pub fn is_window_visible(window: &Window) -> bool {
        ns_window(window).is_some_and(|w| w.isVisible())
    }

    pub fn prepare_main_window(window: &Window) {
        if !crate::ui::glass::native_available() {
            return;
        }
        if let Some(window) = capsule::CapsuleWindow::of(window) {
            window.set_corner_radius(f64::from(f32::from(crate::ui::theme::radius::WINDOW)));
        }
    }

    pub fn prepare_overlay_window(window: &Window) {
        let Some(ns_window) = ns_window(window) else {
            return;
        };
        ns_window.setHasShadow(false);
        ns_window.setIdentifier(Some(&NSString::from_str(OVERLAY_IDENTIFIER)));
        for kind in [
            NSWindowButton::CloseButton,
            NSWindowButton::MiniaturizeButton,
            NSWindowButton::ZoomButton,
        ] {
            if let Some(button) = ns_window.standardWindowButton(kind) {
                button.setHidden(true);
            }
        }
    }

    pub mod capsule {
        use gpui::{App, Render, Window, WindowHandle};
        use objc2::MainThreadMarker;
        use objc2::rc::Retained;
        use objc2_app_kit::{
            NSEvent, NSFloatingWindowLevel, NSScreen, NSStatusWindowLevel, NSWindow,
            NSWindowCollectionBehavior, NSWindowStyleMask,
        };
        use objc2_foundation::NSPoint;

        fn flip_height() -> Option<f64> {
            let mtm = MainThreadMarker::new()?;
            let screens = NSScreen::screens(mtm);
            Some(screens.iter().next()?.frame().size.height)
        }

        #[derive(Clone)]
        pub struct CapsuleWindow(Retained<NSWindow>);

        impl CapsuleWindow {
            pub fn of(window: &Window) -> Option<Self> {
                super::ns_window(window).map(Self)
            }

            pub fn of_handle<V: Render>(handle: &WindowHandle<V>, cx: &mut App) -> Option<Self> {
                handle
                    .update(cx, |_, window, _| Self::of(window))
                    .ok()
                    .flatten()
            }

            pub fn float(&self) -> u32 {
                self.0.setLevel(NSStatusWindowLevel + 5);
                self.0.setCollectionBehavior(
                    NSWindowCollectionBehavior::CanJoinAllSpaces
                        | NSWindowCollectionBehavior::FullScreenAuxiliary
                        | NSWindowCollectionBehavior::Stationary
                        | NSWindowCollectionBehavior::IgnoresCycle,
                );
                self.0.setHidesOnDeactivate(false);
                self.number()
            }

            pub fn number(&self) -> u32 {
                self.0.windowNumber().max(0) as u32
            }

            /// macOS draws a highlight along the top edge of a titled window, even a clear one.
            pub fn make_borderless(&self, cx: &gpui::App) {
                let window = self.0.clone();
                cx.foreground_executor()
                    .spawn(async move {
                        window.setStyleMask(
                            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                        );
                    })
                    .detach();
            }

            /// Moves the window so its top-left corner is at `origin`. Runs on
            /// the next main-thread turn: AppKit reports the move to GPUI
            /// synchronously, and GPUI cannot take that while the caller holds
            /// the app.
            pub fn move_to(&self, origin: [f64; 2], cx: &gpui::App) {
                let window = self.0.clone();
                cx.foreground_executor()
                    .spawn(async move {
                        if let Some(height) = flip_height() {
                            window
                                .setFrameTopLeftPoint(NSPoint::new(origin[0], height - origin[1]));
                        }
                    })
                    .detach();
            }

            pub fn frame(&self) -> Option<[f64; 4]> {
                let height = flip_height()?;
                let f = self.0.frame();
                Some([
                    f.origin.x,
                    height - f.origin.y - f.size.height,
                    f.size.width,
                    f.size.height,
                ])
            }

            pub fn set_shadow(&self, shadow: bool) {
                self.0.setHasShadow(shadow);
            }

            /// AppKit has no public setter for a window's corner radius. This checks that the
            /// private one exists, so a later macOS falls back to its own.
            pub fn set_corner_radius(&self, radius: f64) {
                // SAFETY: checked with respondsToSelector; takes a CGFloat.
                unsafe {
                    let responds: bool = objc2::msg_send![
                        &*self.0,
                        respondsToSelector: objc2::sel!(_setCornerRadius:)
                    ];
                    if responds {
                        let _: () = objc2::msg_send![&*self.0, _setCornerRadius: radius];
                        self.0.invalidateShadow();
                    }
                }
            }

            pub fn set_frame(&self, origin: [f64; 2], size: [f64; 2], cx: &gpui::App) {
                let window = self.0.clone();
                cx.foreground_executor()
                    .spawn(async move {
                        if let Some(height) = flip_height() {
                            let frame = objc2_foundation::NSRect::new(
                                NSPoint::new(origin[0], height - origin[1] - size[1]),
                                objc2_foundation::NSSize::new(size[0], size[1]),
                            );
                            window.setFrame_display(frame, true);
                            window.invalidateShadow();
                        }
                    })
                    .detach();
            }

            pub fn set_ignores_mouse(&self, ignore: bool) {
                if self.0.ignoresMouseEvents() != ignore {
                    self.0.setIgnoresMouseEvents(ignore);
                }
            }

            /// Orders the window in above `parent`, as its child. `key` also gives it the keys,
            /// when Bespoke is the active app. A panel made key in an inactive app deadlocks
            /// GPUI (`prevent_panels_from_taking_focus`), so until then it only comes forward.
            pub fn show_attached(
                &self,
                parent: &CapsuleWindow,
                alpha: f64,
                key: bool,
                cx: &gpui::App,
            ) {
                let (window, parent) = (self.0.clone(), parent.0.clone());
                cx.foreground_executor()
                    .spawn(async move {
                        window.setAlphaValue(alpha);
                        if window.parentWindow().as_deref() != Some(&*parent) {
                            window.setLevel(parent.level());
                            // SAFETY: both are live windows; AppKit retains the child.
                            unsafe {
                                parent.addChildWindow_ordered(
                                    &window,
                                    objc2_app_kit::NSWindowOrderingMode::Above,
                                )
                            };
                        }
                        if !parent.isVisible() {
                            return;
                        }
                        if key && super::app_is_active() {
                            window.makeKeyAndOrderFront(None);
                        } else {
                            window.orderFront(None);
                        }
                    })
                    .detach();
            }

            /// Orders the window in, clear, over `parent` but not as its child: ScreenCaptureKit
            /// records a window's children with it.
            pub fn show_over(&self, parent: &CapsuleWindow, cx: &gpui::App) {
                let (window, parent) = (self.0.clone(), parent.0.clone());
                cx.foreground_executor()
                    .spawn(async move {
                        window.setAlphaValue(0.);
                        window.setLevel(NSFloatingWindowLevel);
                        window.setHidesOnDeactivate(true);
                        if parent.isVisible() {
                            window.orderFront(None);
                        }
                    })
                    .detach();
            }

            /// Takes the keys from `parent`, when `parent` still holds them on the next
            /// main-thread turn. Another panel that took them first, like Annotate's picker,
            /// keeps them.
            pub fn take_keys_from(&self, parent: &CapsuleWindow, cx: &gpui::App) {
                let (window, parent) = (self.0.clone(), parent.0.clone());
                cx.foreground_executor()
                    .spawn(async move {
                        if parent.isKeyWindow() {
                            window.makeKeyAndOrderFront(None);
                        }
                    })
                    .detach();
            }

            pub fn hide_detached(&self, cx: &gpui::App) {
                let window = self.0.clone();
                cx.foreground_executor()
                    .spawn(async move {
                        if let Some(parent) = window.parentWindow() {
                            parent.removeChildWindow(&window);
                        }
                        window.orderOut(None);
                    })
                    .detach();
            }

            pub fn is_visible(&self) -> bool {
                self.0.isVisible()
            }

            pub fn set_alpha(&self, alpha: f64, cx: &gpui::App) {
                let window = self.0.clone();
                cx.foreground_executor()
                    .spawn(async move { window.setAlphaValue(alpha) })
                    .detach();
            }

            pub fn set_visible(&self, visible: bool, cx: &gpui::App) {
                let window = self.0.clone();
                cx.foreground_executor()
                    .spawn(async move {
                        if visible {
                            window.orderFrontRegardless();
                        } else {
                            window.orderOut(None);
                        }
                    })
                    .detach();
            }
        }

        pub fn pointer() -> Option<([f64; 2], bool)> {
            let height = flip_height()?;
            let p = NSEvent::mouseLocation();
            let down = NSEvent::pressedMouseButtons() & 1 != 0;
            Some(([p.x, height - p.y], down))
        }
    }

    /// Titles the Window menu, which GPUI requires to be named "Window".
    pub fn set_window_menu_title(title: &str) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        let title = NSString::from_str(title);
        let Some(menu) = app.windowsMenu() else {
            return;
        };
        menu.setTitle(&title);
        // SAFETY: AppKit keeps the menu bar, the parent, while the app runs.
        let Some(parent) = (unsafe { menu.supermenu() }) else {
            return;
        };
        // `itemAtIndex` raises an exception for an index it doesn't have.
        let index = parent.indexOfItemWithSubmenu(Some(&menu));
        if index >= 0
            && let Some(item) = parent.itemAtIndex(index)
        {
            item.setTitle(&title);
        }
    }

    /// Whether Bespoke is the active app. False off the main thread.
    pub fn app_is_active() -> bool {
        MainThreadMarker::new().is_some_and(|mtm| NSApplication::sharedApplication(mtm).isActive())
    }

    pub fn set_activation_policy_regular(regular: bool) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let policy = if regular {
            NSApplicationActivationPolicy::Regular
        } else {
            NSApplicationActivationPolicy::Accessory
        };
        NSApplication::sharedApplication(mtm).setActivationPolicy(policy);
    }

    pub fn set_app_appearance(dark: Option<bool>) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        let appearance = dark.and_then(|dark| {
            // SAFETY: the appearance name constants are static NSStrings.
            let name = unsafe {
                if dark {
                    NSAppearanceNameDarkAqua
                } else {
                    NSAppearanceNameAqua
                }
            };
            NSAppearance::appearanceNamed(name)
        });
        app.setAppearance(appearance.as_deref());
    }

    const OVERLAY_IDENTIFIER: &str = "bespoke-overlay";
    static PANEL_CAN_BECOME_KEY: std::sync::OnceLock<objc2::runtime::Imp> =
        std::sync::OnceLock::new();

    fn is_overlay(window: &AnyObject) -> bool {
        // SAFETY: `identifier` returns an autoreleased NSString or nil.
        let identifier: Option<Retained<NSString>> = unsafe { msg_send![window, identifier] };
        identifier.is_some_and(|id| id.to_string() == OVERLAY_IDENTIFIER)
    }

    /// GPUI's popup panel class answers YES to `canBecomeKeyWindow`. The class
    /// method is swapped for one that answers NO in two cases.
    ///
    /// The overlay never takes the keys: a click on it would take keyboard
    /// focus from the app the user is dictating into.
    ///
    /// No panel takes the keys while Bespoke is inactive. GPUI's panels are
    /// nonactivating, so a click on one in an inactive app makes it key without
    /// activating the app. Cocoa then sends the main window a spurious
    /// `windowDidBecomeKey`, and GPUI answers it with `resignKeyWindow` while
    /// it holds that window's lock. The resign notification takes the same
    /// lock, and the main thread never returns.
    ///
    /// Other panels keep GPUI's answer in an active app: a dialog and
    /// Annotate's target picker need the keys.
    pub fn prevent_panels_from_taking_focus() {
        extern "C" fn can_become_key(this: &AnyObject, sel: Sel) -> Bool {
            if is_overlay(this) || !app_is_active() {
                return Bool::NO;
            }
            let Some(original) = PANEL_CAN_BECOME_KEY.get() else {
                return Bool::YES;
            };
            // SAFETY: `original` is GPUIPanel's `BOOL (id, SEL)`
            // implementation of the same selector.
            let original: extern "C" fn(&AnyObject, Sel) -> Bool =
                unsafe { std::mem::transmute(*original) };
            original(this, sel)
        }
        let Some(class) = AnyClass::get(c"GPUIPanel") else {
            log::warn!("GPUIPanel class not found; panels may take focus when clicked");
            return;
        };
        let sel = sel!(canBecomeKeyWindow);
        // SAFETY: looks up and replaces an existing `BOOL (id, SEL)` method
        // with one of the same signature.
        unsafe {
            let method = objc2::ffi::class_getInstanceMethod(class, sel);
            if let Some(original) = objc2::ffi::method_getImplementation(method) {
                let _ = PANEL_CAN_BECOME_KEY.set(original);
            }
            objc2::ffi::class_replaceMethod(
                class as *const AnyClass as *mut AnyClass,
                sel,
                std::mem::transmute::<
                    extern "C" fn(&AnyObject, Sel) -> Bool,
                    unsafe extern "C-unwind" fn(),
                >(can_become_key),
                c"c@:".as_ptr(),
            );
        }
    }

    type DidBecomeKey = extern "C" fn(&AnyObject, Sel, *mut AnyObject);
    static WINDOW_DID_BECOME_KEY: std::sync::OnceLock<objc2::runtime::Imp> =
        std::sync::OnceLock::new();
    static PANEL_DID_BECOME_KEY: std::sync::OnceLock<objc2::runtime::Imp> =
        std::sync::OnceLock::new();

    /// Keeps a spurious `windowDidBecomeKey` from deadlocking the main thread.
    /// Cocoa sends one to the previous key window when a panel becomes key in
    /// an inactive app. GPUI answers it with `resignKeyWindow` while it holds
    /// the window's lock, and the resign notification that call sends takes the
    /// same lock. The wrappers send `resignKeyWindow` first, with no lock held,
    /// so GPUI's handler only runs for a window that is key.
    pub fn prevent_key_status_deadlock() {
        fn did_become_key(
            gpui: &std::sync::OnceLock<objc2::runtime::Imp>,
            this: &AnyObject,
            sel: Sel,
            notification: *mut AnyObject,
        ) {
            // SAFETY: `this` is a GPUI window, an NSWindow. `isKeyWindow` returns
            // a BOOL and `resignKeyWindow` takes no arguments.
            let is_key: bool = unsafe { msg_send![this, isKeyWindow] };
            if !is_key {
                let _: () = unsafe { msg_send![this, resignKeyWindow] };
                return;
            }
            let Some(gpui) = gpui.get() else {
                return;
            };
            // SAFETY: `gpui` is GPUI's `void (id, SEL, id)` implementation of
            // the same selector.
            let gpui: DidBecomeKey = unsafe { std::mem::transmute(*gpui) };
            gpui(this, sel, notification)
        }
        extern "C" fn window_did_become_key(this: &AnyObject, sel: Sel, note: *mut AnyObject) {
            did_become_key(&WINDOW_DID_BECOME_KEY, this, sel, note)
        }
        extern "C" fn panel_did_become_key(this: &AnyObject, sel: Sel, note: *mut AnyObject) {
            did_become_key(&PANEL_DID_BECOME_KEY, this, sel, note)
        }
        let wrappers: [(_, _, DidBecomeKey); 2] = [
            (c"GPUIWindow", &WINDOW_DID_BECOME_KEY, window_did_become_key),
            (c"GPUIPanel", &PANEL_DID_BECOME_KEY, panel_did_become_key),
        ];
        let sel = sel!(windowDidBecomeKey:);
        for (name, gpui, wrapper) in wrappers {
            let Some(class) = AnyClass::get(name) else {
                log::warn!("{name:?} class not found; a panel's focus may hang the app");
                continue;
            };
            // SAFETY: looks up and replaces an existing `void (id, SEL, id)`
            // method with one of the same signature.
            unsafe {
                let method = objc2::ffi::class_getInstanceMethod(class, sel);
                let Some(original) = objc2::ffi::method_getImplementation(method) else {
                    log::warn!("{name:?} has no windowDidBecomeKey:; left as it is");
                    continue;
                };
                if gpui.set(original).is_err() {
                    continue;
                }
                objc2::ffi::class_replaceMethod(
                    class as *const AnyClass as *mut AnyClass,
                    sel,
                    std::mem::transmute::<DidBecomeKey, unsafe extern "C-unwind" fn()>(wrapper),
                    c"v@:@".as_ptr(),
                );
            }
        }
    }

    static LAUNCH_AS_ACCESSORY: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    static SET_POLICY: std::sync::OnceLock<objc2::runtime::Imp> = std::sync::OnceLock::new();

    /// Launches the app without a Dock icon. GPUI sets the Regular policy
    /// when launching finishes, and demoting it to Accessory afterwards is
    /// the transition that left a Dock icon behind on macOS 26 (#1787). So
    /// the launch-time call is answered with Accessory instead; showing the
    /// window later promotes the app, which is the supported direction.
    /// Call after `Application::new` and before `run`.
    pub fn launch_as_accessory() {
        extern "C" fn set_activation_policy(this: &AnyObject, sel: Sel, policy: isize) -> Bool {
            let policy = if policy == objc2_app_kit::NSApplicationActivationPolicy::Regular.0
                && LAUNCH_AS_ACCESSORY.swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                objc2_app_kit::NSApplicationActivationPolicy::Accessory.0
            } else {
                policy
            };
            let Some(original) = SET_POLICY.get() else {
                return Bool::NO;
            };
            // SAFETY: `original` is NSApplication's `BOOL (id, SEL, NSInteger)`
            // implementation of the same selector.
            let original: extern "C" fn(&AnyObject, Sel, isize) -> Bool =
                unsafe { std::mem::transmute(*original) };
            original(this, sel, policy)
        }

        let Some(class) = AnyClass::get(c"GPUIApplication") else {
            log::warn!("GPUIApplication class not found; launching with a Dock icon");
            return;
        };
        let sel = sel!(setActivationPolicy:);
        // SAFETY: looks up and replaces an instance method with one of the
        // same `BOOL (id, SEL, NSInteger)` signature, before the app runs.
        unsafe {
            let method = objc2::ffi::class_getInstanceMethod(class, sel);
            let Some(original) = objc2::ffi::method_getImplementation(method) else {
                return;
            };
            if SET_POLICY.set(original).is_err() {
                return;
            }
            LAUNCH_AS_ACCESSORY.store(true, std::sync::atomic::Ordering::SeqCst);
            objc2::ffi::class_replaceMethod(
                class as *const AnyClass as *mut AnyClass,
                sel,
                std::mem::transmute::<
                    extern "C" fn(&AnyObject, Sel, isize) -> Bool,
                    unsafe extern "C-unwind" fn(),
                >(set_activation_policy),
                c"c@:q".as_ptr(),
            );
        }
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXIsProcessTrustedWithOptions(options: *const AnyObject) -> bool;
    }

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {}

    pub fn accessibility_granted() -> bool {
        // SAFETY: no arguments; reads the process's TCC state.
        unsafe { AXIsProcessTrusted() }
    }

    pub fn request_accessibility() {
        let key = NSString::from_str("AXTrustedCheckOptionPrompt");
        let value = NSNumber::new_bool(true);
        let options = NSDictionary::from_slices(&[&*key], &[&*value]);
        // SAFETY: NSDictionary is toll-free bridged to CFDictionaryRef.
        unsafe {
            AXIsProcessTrustedWithOptions(Retained::as_ptr(&options).cast());
        }
    }

    fn audio_media_type() -> Retained<NSString> {
        NSString::from_str("soun")
    }

    pub fn microphone_granted() -> bool {
        microphone_authorization() == 3
    }

    /// `AVAuthorizationStatus` for audio: 0 not determined, 1 restricted, 2 denied, 3 granted.
    pub fn microphone_authorization() -> isize {
        let media_type = audio_media_type();
        // SAFETY: class method returning an NSInteger status.
        unsafe { msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: &*media_type] }
    }

    /// Shows the microphone permission prompt (only the first time; later
    /// calls return immediately with the stored answer).
    pub fn request_microphone() {
        let media_type = audio_media_type();
        let handler = block2::RcBlock::new(|granted: Bool| {
            log::info!(
                "Microphone permission request finished: {}",
                granted.as_bool()
            );
        });
        // SAFETY: the completion handler is a `void (^)(BOOL)` block.
        unsafe {
            let _: () = msg_send![
                class!(AVCaptureDevice),
                requestAccessForMediaType: &*media_type,
                completionHandler: &*handler
            ];
        }
    }

    pub struct CursorScreen {
        pub display_id: u32,
        pub width: f64,
        pub visible_bottom: f64,
    }

    impl CursorScreen {
        pub fn current() -> Option<Self> {
            let mtm = MainThreadMarker::new()?;
            let mouse: NSPoint = NSEvent::mouseLocation();
            let screens = NSScreen::screens(mtm);
            let contains = |rect: NSRect| {
                mouse.x >= rect.origin.x
                    && mouse.x < rect.origin.x + rect.size.width
                    && mouse.y >= rect.origin.y
                    && mouse.y < rect.origin.y + rect.size.height
            };
            let screen = screens
                .iter()
                .find(|screen| contains(screen.frame()))
                .or_else(|| NSScreen::mainScreen(mtm))?;
            let frame = screen.frame();
            let visible = screen.visibleFrame();
            let key = NSString::from_str("NSScreenNumber");
            let number = screen.deviceDescription().objectForKey(&key)?;
            let number = number.downcast::<NSNumber>().ok()?;
            Some(Self {
                display_id: number.unsignedIntValue(),
                width: frame.size.width,
                visible_bottom: frame.origin.y + frame.size.height - visible.origin.y,
            })
        }
    }
}
